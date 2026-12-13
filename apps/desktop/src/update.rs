//! Checking for a newer Veena Music, and installing it.
//!
//! The newest build is the `nightly` release on GitHub. When this copy was
//! installed with `install.sh` (into `~/.local/bin`), it can replace itself:
//! download the archive, unpack it, run its `install.sh`, then restart.
//! Copies anywhere else (a package, a build folder) open the download page.

use std::path::{Path, PathBuf};
use std::process::Command;

use slint::{ComponentHandle, Weak};

use crate::AppWindow;

/// The commit this copy was built from; empty for a local build.
pub const COMMIT: &str = env!("VEENA_COMMIT");
const RELEASE_PAGE: &str = "https://github.com/HarryL0L/Veena-music/releases/tag/nightly";

/// The archive for this computer, as the release names it.
fn asset() -> String {
    format!("veena-music-linux-{}.tar.gz", std::env::consts::ARCH)
}

/// "Version 0.2.0 · build abc1234", for the About row.
pub fn version_line() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match COMMIT.get(..7) {
        Some(build) => format!("Version {version} · build {build}"),
        None => format!("Version {version} · development build"),
    }
}

/// Wire the Settings row: check quietly now, act on its button later.
pub fn start(window: &AppWindow, check_now: bool) {
    window.set_app_version(version_line().into());
    idle(window);
    let weak = window.as_weak();
    window.on_app_update(move || {
        let Some(w) = weak.upgrade() else { return };
        match w.get_app_update_action().as_str() {
            "Update" if self_installed() => download(weak.clone()),
            "Update" => open(RELEASE_PAGE),
            "Restart" => restart(),
            "" => {}
            _ => check(weak.clone()),
        }
    });
    if check_now && !COMMIT.is_empty() {
        check(window.as_weak());
    }
}

fn idle(w: &AppWindow) {
    set(
        w,
        "Check for updates",
        "Looks for a newer Veena each time it opens, too.",
        "Check",
    );
}

fn set(w: &AppWindow, title: &str, note: &str, action: &str) {
    w.set_app_update_title(title.into());
    w.set_app_update_note(note.into());
    w.set_app_update_action(action.into());
}

/// Run `work` on a thread and show what it returns on the window.
fn off_thread<T: Send + 'static>(
    weak: Weak<AppWindow>,
    work: impl FnOnce() -> T + Send + 'static,
    then: impl FnOnce(&AppWindow, T) + Send + 'static,
) {
    std::thread::spawn(move || {
        let result = work();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                then(&w, result);
            }
        });
    });
}

fn check(weak: Weak<AppWindow>) {
    if let Some(w) = weak.upgrade() {
        set(&w, "Check for updates", "Checking…", "");
    }
    off_thread(
        weak,
        || veena_ffi::check_app_update(COMMIT.to_owned(), asset()),
        |w, result| match result {
            Ok(info) if info.available => {
                let how = if self_installed() {
                    "Downloads and installs it here."
                } else {
                    "Opens the download page."
                };
                let note = format!(
                    "{} · {} · {}. {how}",
                    info.title,
                    info.date,
                    megabytes(info.size_bytes)
                );
                set(w, "New version ready", &note, "Update");
            }
            Ok(info) if !info.known => {
                let note = format!(
                    "Development build. The newest is {}: {}",
                    info.latest, info.title
                );
                set(w, "Check for updates", &note, "Check");
            }
            Ok(_) => set(
                w,
                "Check for updates",
                "You have the newest version.",
                "Check",
            ),
            Err(e) => set(
                w,
                "Check for updates",
                &format!("Couldn't check: {e}"),
                "Check",
            ),
        },
    );
}

fn megabytes(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1_000_000.0)
}

struct Progress(Weak<AppWindow>);

impl veena_ffi::DownloadProgress for Progress {
    fn on_progress(&self, received: u64, total: u64) {
        let percent = (received * 100).checked_div(total).unwrap_or(0);
        let note = format!("{percent}% of {}", megabytes(total));
        let _ = self
            .0
            .upgrade_in_event_loop(move |w| w.set_app_update_note(note.into()));
    }
}

fn download(weak: Weak<AppWindow>) {
    if let Some(w) = weak.upgrade() {
        set(&w, "Downloading the new version…", "Starting…", "");
    }
    let progress = Progress(weak.clone());
    off_thread(
        weak,
        move || install(progress),
        |w, result| match result {
            Ok(()) => set(
                w,
                "New version installed",
                "Restart Veena to use it.",
                "Restart",
            ),
            Err(e) => set(w, "Couldn't update", &e, "Check"),
        },
    );
}

/// Download, unpack and install the newest build over this one.
fn install(progress: Progress) -> Result<(), String> {
    let dir = private_dir().map_err(|e| format!("Couldn't make a folder for it: {e}"))?;
    let result = install_from(&dir, progress);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// A new folder in the temporary directory that only this user can enter.
/// The shared temporary directory is writable by everyone, so the name is
/// unguessable and the folder must not exist already: another user's folder
/// (or link) of the same name is never reused.
fn private_dir() -> std::io::Result<PathBuf> {
    use std::hash::{BuildHasher, RandomState};
    use std::os::unix::fs::DirBuilderExt;
    let mut last = None;
    for attempt in 0..8u32 {
        let random = RandomState::new().hash_one((std::process::id(), attempt));
        let dir = std::env::temp_dir().join(format!("veena-update-{random:016x}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::ErrorKind::AlreadyExists.into()))
}

fn install_from(dir: &Path, progress: Progress) -> Result<(), String> {
    let archive = dir.join(asset());
    veena_ffi::download_app_update(asset(), archive.display().to_string(), Box::new(progress))
        .map_err(|e| format!("Couldn't download it: {e}"))?;
    run(
        Command::new("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(dir),
        "unpack it",
    )?;
    // The archive holds one folder, named like the file.
    let folder = dir.join(asset().trim_end_matches(".tar.gz"));
    let script = folder.join("install.sh");
    if !script.is_file() {
        return Err("The download has no install.sh.".into());
    }
    run(Command::new("sh").arg(&script), "install it")
}

fn run(command: &mut Command, what: &str) -> Result<(), String> {
    match command.output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let said = String::from_utf8_lossy(&out.stderr);
            Err(format!("Couldn't {what}: {}", said.trim()))
        }
        Err(e) => Err(format!("Couldn't {what}: {e}")),
    }
}

/// Where `install.sh` puts the app.
fn bin_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_BIN_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin")))
}

/// Whether this copy is the one `install.sh` put in place, so replacing
/// it is ours to do (and needs no root).
fn self_installed() -> bool {
    let (Ok(exe), Some(bin)) = (std::env::current_exe(), bin_dir()) else {
        return false;
    };
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    exe.parent().is_some_and(|dir| real(dir) == real(&bin))
}

/// Start the new copy once this one has gone, then quit.
fn restart() {
    if let Some(exe) = bin_dir().map(|bin| bin.join("veena-desktop")) {
        // A moment's wait lets this copy let go of the media keys first.
        let _ = Command::new("sh")
            .arg("-c")
            .arg("sleep 1; exec \"$0\"")
            .arg(exe)
            .spawn();
    }
    let _ = slint::quit_event_loop();
}

fn open(url: &str) {
    let _ = Command::new("xdg-open").arg(url).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_archive_for_this_computer() {
        let name = asset();
        assert!(name.starts_with("veena-music-linux-") && name.ends_with(".tar.gz"));
    }

    #[test]
    fn makes_a_fresh_private_folder() {
        use std::os::unix::fs::PermissionsExt;
        let (a, b) = (private_dir().unwrap(), private_dir().unwrap());
        assert_ne!(a, b);
        let mode = std::fs::metadata(&a).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let _ = std::fs::remove_dir(&a);
        let _ = std::fs::remove_dir(&b);
    }

    #[test]
    fn shows_the_build() {
        let line = version_line();
        assert!(line.starts_with("Version "));
        assert!(line.contains("build"));
    }
}
