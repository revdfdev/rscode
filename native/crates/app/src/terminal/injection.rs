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
            for (source, dest) in ZSH_DOTFILES {
                files_to_copy.push((Path::new(scripts.as_ref()).join(source), zdotdir.join(dest)));
            }
            new_args
        }
        _ => return None,
    };
    Some(Injection { args: new_args, env, files_to_copy })
}

/// The upstream scripts and the dotfiles they become in `zsh_folder`.
const ZSH_DOTFILES: [(&str, &str); 4] =
    [("shellIntegration-rc.zsh", ".zshrc"), ("shellIntegration-profile.zsh", ".zprofile"), ("shellIntegration-env.zsh", ".zshenv"), ("shellIntegration-login.zsh", ".zlogin")];

/// The `ZDOTDIR` of an injected zsh, in RSCode's own data: nobody can change it who cannot change the settings too,
/// where terminalProcess.ts uses the temp folder all users share. Absolute, as zsh starts in the terminal's folder.
pub fn zsh_folder(user_data: &Path) -> PathBuf {
    let folder = user_data.join("CachedData/shell-integration-zsh");
    std::path::absolute(&folder).unwrap_or(folder)
}

/// Creates `zsh_folder` and takes the write access of others from the user data folder, `CachedData` and it: many Linux
/// systems make new folders writable by the user's group. Each is locked before the one in it is looked at, so nobody
/// can swap that one afterwards. A link below the user data and a folder of another user are refused, also for root.
/// A zsh folder others could write to is cleaned. On macOS an access control list can let others write whatever the mode
/// is, so those of `CachedData` and the zsh folder are removed. Whoever can write above the user data can replace the settings too.
pub fn create_zsh_folder(folder: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    // SAFETY: geteuid takes no arguments, touches no memory of ours and cannot fail.
    let user = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let user = 0;
    create_zsh_folder_of(folder, user)
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn create_zsh_folder_of(folder: &Path, user: u32) -> std::io::Result<()> {
    // `ZDOTDIR` is passed on as text.
    if folder.to_str().is_none() {
        return Err(std::io::Error::other("the path is not valid UTF-8"));
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    let folders: Vec<&Path> = folder.ancestors().take(3).collect();
    for (depth, folder) in folders.into_iter().rev().enumerate() {
        if depth > 0 && std::fs::symlink_metadata(folder).is_ok_and(|data| data.is_symlink()) {
            return Err(std::io::Error::other(format!("{} is a symbolic link", folder.display())));
        }
        builder.create(folder)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            // Looked at before the mode: a launch at the same time changes the mode before it removes the list.
            #[cfg(target_os = "macos")]
            let has_acl = depth > 0 && acl::exists(folder)?;
            #[cfg(not(target_os = "macos"))]
            let has_acl = false;
            let metadata = std::fs::metadata(folder)?;
            if metadata.uid() != user {
                return Err(std::io::Error::other(format!("{} belongs to another user", folder.display())));
            }
            if depth == 2 {
                if has_acl || metadata.mode() & 0o777 != 0o700 {
                    // Closed to others but not 0700 until it is clean: a launch at the same time, or the next one after
                    // a crash, cleans it too.
                    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o711))?;
                    #[cfg(target_os = "macos")]
                    acl::remove(folder)?;
                    clean_zsh_folder(folder)?;
                    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
                }
                continue;
            }
            if metadata.mode() & 0o022 != 0 {
                std::fs::set_permissions(folder, std::fs::Permissions::from_mode(metadata.mode() & !0o022))?;
            }
            #[cfg(target_os = "macos")]
            if has_acl {
                acl::remove(folder)?;
            }
        }
    }
    Ok(())
}

/// The access control list of a file (acl(3)), which std and the libc crate do not have.
#[cfg(target_os = "macos")]
mod acl {
    use std::ffi::{CString, c_char, c_int, c_uint, c_void};
    use std::io::{Error, ErrorKind, Result};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const ACL_TYPE_EXTENDED: c_uint = 0x100;

    unsafe extern "C" {
        fn acl_get_file(path: *const c_char, kind: c_uint) -> *mut c_void;
        fn acl_init(count: c_int) -> *mut c_void;
        fn acl_set_file(path: *const c_char, kind: c_uint, acl: *mut c_void) -> c_int;
        fn acl_free(acl: *mut c_void) -> c_int;
    }

    pub fn exists(path: &Path) -> Result<bool> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the path is NUL-terminated and outlives the call, which returns a list we own or null.
        let acl = unsafe { acl_get_file(path.as_ptr(), ACL_TYPE_EXTENDED) };
        if acl.is_null() {
            let error = Error::last_os_error();
            return if error.kind() == ErrorKind::NotFound { Ok(false) } else { Err(error) };
        }
        // SAFETY: the list is not null, came from `acl_get_file` and is freed only here.
        unsafe { acl_free(acl) };
        Ok(true)
    }

    /// Sets a list without entries.
    pub fn remove(path: &Path) -> Result<()> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: takes a number and returns a list we own or null.
        let acl = unsafe { acl_init(0) };
        if acl.is_null() {
            return Err(Error::last_os_error());
        }
        // SAFETY: the path is NUL-terminated, and it and the list outlive the call, which copies the list.
        let result = match unsafe { acl_set_file(path.as_ptr(), ACL_TYPE_EXTENDED, acl) } {
            0 => Ok(()),
            _ => Err(Error::last_os_error()),
        };
        // SAFETY: the list is not null, came from `acl_init` and is freed only here.
        unsafe { acl_free(acl) };
        result
    }
}

/// Removes what `replace_file` does not replace, as zsh also reads other files, such as a compiled `.zshrc.zwc`. The
/// dotfiles and staged copies stay: they can be those of a launch at the same time, and each launch replaces all four
/// dotfiles before its zsh starts.
#[cfg(unix)]
fn clean_zsh_folder(folder: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let kept = name.as_encoded_bytes().ends_with(b".new") || ZSH_DOTFILES.iter().any(|(_, dotfile)| name == *dotfile);
        let removed = entry.file_type().and_then(|kind| match kind {
            kind if kind.is_dir() => std::fs::remove_dir_all(entry.path()),
            kind if kind.is_file() && kept => Ok(()),
            _ => std::fs::remove_file(entry.path()),
        });
        if let Err(error) = removed
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    Ok(())
}

/// Copies a dotfile to a new file beside `dest` and renames it into place: a read-only `dest` is no obstacle, a link
/// is never written through, and a zsh that is starting never finds the file missing or half written.
pub fn replace_file(source: &Path, dest: &Path) -> std::io::Result<()> {
    let mut source = std::fs::File::open(source)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let (staged, mut file) = loop {
        let staged = dest.with_extension(format!("{}-{}.new", std::process::id(), NEXT_STAGED.fetch_add(1, Ordering::Relaxed)));
        match options.open(&staged) {
            Ok(file) => break (staged, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    };
    std::io::copy(&mut source, &mut file).and_then(|_| std::fs::rename(&staged, dest)).inspect_err(|_| {
        _ = std::fs::remove_file(&staged);
    })
}

static NEXT_STAGED: AtomicU64 = AtomicU64::new(0);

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

    #[test]
    fn the_zsh_folder_of_a_relative_data_folder_is_absolute() {
        let expected = std::env::current_dir().unwrap().join("data/CachedData/shell-integration-zsh");
        assert_eq!(zsh_folder(Path::new("data")), expected);
    }

    #[cfg(unix)]
    #[test]
    fn a_zsh_folder_that_is_not_utf_8_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let name = format!("rscode-zsh-bytes-{}-", std::process::id());
        let root = std::env::temp_dir().join(std::ffi::OsStr::from_bytes(&[name.as_bytes(), b"\xff"].concat()));
        assert!(create_zsh_folder(&zsh_folder(&root)).is_err());
        assert!(!root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_write_to_the_zsh_folder() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rscode-zsh-folder-{}", std::process::id()));
        let folder = zsh_folder(&root);
        let folders = [root.clone(), root.join("CachedData"), folder.clone()];
        std::fs::create_dir_all(&folder).unwrap();
        for path in &folders {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o777)).unwrap();
        }
        let user = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&root).unwrap());
        assert!(create_zsh_folder_of(&folder, user + 1).is_err());
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o777, "another user's folder is left as it is");
        for name in [".zshrc.zwc", ".zlogout", ".zshenv", ".zshrc.1-0.new"] {
            std::fs::write(folder.join(name), name).unwrap();
        }
        std::fs::create_dir_all(folder.join(".zshrc/planted")).unwrap();
        std::os::unix::fs::symlink(&root, folder.join(".zlogin")).unwrap();
        create_zsh_folder(&folder).unwrap();
        for (path, mode) in folders.iter().zip([0o755, 0o755, 0o700]) {
            assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, mode, "{}", path.display());
        }
        let mut left: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, [".zshenv", ".zshrc.1-0.new"], "only what a launch at the same time can have copied stays");
        std::fs::remove_dir_all(&folder).unwrap();
        create_zsh_folder(&folder).unwrap();
        assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
        std::fs::remove_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&root, &folder).unwrap();
        assert!(create_zsh_folder(&folder).is_err());
        std::fs::remove_dir_all(root.join("CachedData")).unwrap();
        std::fs::create_dir(root.join("cache")).unwrap();
        std::os::unix::fs::symlink(root.join("cache"), root.join("CachedData")).unwrap();
        assert!(create_zsh_folder(&folder).is_err());
        assert_eq!(std::fs::read_dir(root.join("cache")).unwrap().count(), 0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_access_control_list_does_not_open_the_zsh_folder() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rscode-zsh-acl-{}", std::process::id()));
        let folder = zsh_folder(&root);
        create_zsh_folder(&folder).unwrap();
        let cached = root.join("CachedData");
        assert!(!acl::exists(&cached).unwrap() && !acl::exists(&folder).unwrap());
        let allow = |path: &Path| {
            let rule = "everyone allow list,search,add_file,add_subdirectory,delete_child,file_inherit,directory_inherit";
            assert!(std::process::Command::new("/bin/chmod").args(["+a", rule]).arg(path).status().unwrap().success());
            assert!(acl::exists(path).unwrap());
        };
        allow(&folder);
        std::fs::write(folder.join(".zshrc.zwc"), "planted").unwrap();
        assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700, "the mode does not show the list");
        create_zsh_folder(&folder).unwrap();
        assert!(!acl::exists(&folder).unwrap());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
        // A new zsh folder would inherit the list of `CachedData`.
        std::fs::remove_dir(&folder).unwrap();
        allow(&cached);
        create_zsh_folder(&folder).unwrap();
        assert!(!acl::exists(&cached).unwrap() && !acl::exists(&folder).unwrap());
        let (source, dest) = (root.join("source"), folder.join(".zshrc"));
        std::fs::write(&source, "script").unwrap();
        replace_file(&source, &dest).unwrap();
        assert!(!acl::exists(&dest).unwrap());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn launches_at_the_same_time_keep_their_zsh_dotfiles() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rscode-zsh-launches-{}", std::process::id()));
        let folder = zsh_folder(&root);
        std::fs::create_dir_all(&folder).unwrap();
        let source = root.join("source");
        std::fs::write(&source, "script").unwrap();
        for _ in 0..50 {
            std::fs::write(folder.join(".zshrc.zwc"), "planted").unwrap();
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o777)).unwrap();
            let start = std::sync::Barrier::new(3);
            std::thread::scope(|scope| {
                for _ in 0..3 {
                    scope.spawn(|| {
                        start.wait();
                        create_zsh_folder(&folder).unwrap();
                        assert!(!folder.join(".zshrc.zwc").exists());
                        for (_, dotfile) in ZSH_DOTFILES {
                            replace_file(&source, &folder.join(dotfile)).unwrap();
                        }
                    });
                }
            });
            assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 4);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_zsh_dotfile_is_not_copied_through_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("rscode-dotfile-link-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let (source, mine, dest) = (root.join("source"), root.join("mine"), root.join(".zshrc"));
        std::fs::write(&source, "script").unwrap();
        std::fs::write(&mine, "mine").unwrap();
        std::os::unix::fs::symlink(&mine, &dest).unwrap();
        // Other tests of this process take staged names too.
        let next = NEXT_STAGED.load(Ordering::Relaxed);
        for staged in next..next + 64 {
            std::os::unix::fs::symlink(&mine, dest.with_extension(format!("{}-{staged}.new", std::process::id()))).unwrap();
        }
        replace_file(&source, &dest).unwrap();
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "script");
        assert_eq!(std::fs::symlink_metadata(&dest).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_zsh_dotfile_replaces_a_read_only_one() {
        let root = std::env::temp_dir().join(format!("rscode-dotfile-{}", std::process::id()));
        std::fs::create_dir_all(root.join("zsh")).unwrap();
        let (source, dest) = (root.join("source"), root.join("zsh/.zshrc"));
        std::fs::write(&source, "script").unwrap();
        let writable = std::fs::metadata(&source).unwrap().permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&source, read_only).unwrap();
        for _ in 0..2 {
            replace_file(&source, &dest).unwrap();
            assert_eq!(std::fs::read_to_string(&dest).unwrap(), "script");
            std::fs::set_permissions(&dest, std::fs::metadata(&source).unwrap().permissions()).unwrap();
        }
        assert!(replace_file(&root.join("missing"), &dest).is_err());
        assert_eq!(std::fs::read_dir(root.join("zsh")).unwrap().count(), 1, "no staged copy is left behind");
        for file in [&source, &dest] {
            std::fs::set_permissions(file, writable.clone()).unwrap();
        }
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
