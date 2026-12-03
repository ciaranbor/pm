//! The `$HOME` stand-in every global-tier path uses under `cfg(test)`.

use std::sync::OnceLock;

use super::owner::owner_is_gone;

static TEST_HOME: OnceLock<std::path::PathBuf> = OnceLock::new();

const TEST_HOME_PREFIX: &str = "pm-test-home-";

/// Remove `pm-test-home-<pid>` dirs whose test binary is gone.
fn reap_dead_test_homes() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let self_pid = std::process::id();
    for entry in entries.flatten() {
        let Ok(fname) = entry.file_name().into_string() else {
            continue;
        };
        let Some(pid) = fname
            .strip_prefix(TEST_HOME_PREFIX)
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        let made = || {
            entry
                .metadata()
                .and_then(|m| m.created())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
        };
        if pid == self_pid || !owner_is_gone(pid, made) {
            continue;
        }
        let _ = std::fs::remove_dir_all(entry.path());
    }
}

extern "C" fn atexit_remove_test_home() {
    if let Some(home) = TEST_HOME.get() {
        let _ = std::fs::remove_dir_all(home);
    }
}

/// Where [`test_home`] puts this binary's home.
pub(super) fn test_home_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("{TEST_HOME_PREFIX}{}", std::process::id()))
}

/// The `$HOME` stand-in every global-tier path uses under `cfg(test)`: one
/// `pm-test-home-<pid>` temp dir per test binary, shared by all its tests.
/// The global asset tier is installed in it before any test sees it: a
/// first install writes temp files into directories a concurrent install is
/// listing and copying, while a later one finds everything up to date and
/// writes nothing. Tests may read the tier freely; a test that needs to
/// *mutate* it must use the explicit-dir variants against its own tempdir.
pub fn test_home() -> &'static std::path::Path {
    TEST_HOME.get_or_init(|| {
        super::guardian::guard_run();
        reap_dead_test_homes();
        let dir = test_home_path();
        // Pid reuse: a stale dir under our own pid holds another run's state.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test home");
        // Safety: `libc::atexit` is always safe to call; the handler only
        // removes a directory.
        unsafe {
            libc::atexit(atexit_remove_test_home);
        }
        crate::commands::skills::install_global_in(&crate::commands::skills::GlobalStore::at(&dir))
            .expect("install the global tier into the test home");
        dir
    })
}
