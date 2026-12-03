//! Sets `PM_VERSION`, the version pm reports, and `PM_TARGET`, the target
//! triple `pm update` fetches the binary of.
//!
//! A release build (`PM_RELEASE=1`, as CI builds) reports the Cargo.toml
//! version alone. Any other build appends what `git describe` says of the
//! checkout as semver build metadata — `0.2.0+3.gabc1234.dirty` — so a
//! build from source is never mistaken for the release it started from.
//! In a git checkout a `git describe` that keeps failing fails the build:
//! cargo caches a build script's output until a watched file changes, so a
//! version silently missing its metadata would stick.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=PM_RELEASE");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!(
        "cargo:rustc-env=PM_TARGET={}",
        std::env::var("TARGET").expect("cargo sets TARGET")
    );
    let base = std::env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let version = if std::env::var("PM_RELEASE").as_deref() == Ok("1") {
        base
    } else {
        watch_git(&manifest);
        if manifest.join(".git").exists() {
            match describe_retrying(&manifest) {
                Ok(build) => format!("{base}+{build}"),
                Err(e) => panic!("`git describe` failed in {}: {e}", manifest.display()),
            }
        } else {
            describe(&manifest).map_or(base.clone(), |build| format!("{base}+{build}"))
        }
    };
    println!("cargo:rustc-env=PM_VERSION={version}");
}

/// `git`'s trimmed stdout, or why it gave none. Optional locks are off so
/// a build never holds the index lock a concurrent git command needs.
fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    match (out.status.success(), stdout.is_empty(), stderr.is_empty()) {
        (true, false, _) => Ok(stdout),
        (_, _, false) => Err(stderr),
        (true, true, true) => Err("printed nothing".to_string()),
        (false, _, true) => Err(format!("exited with {}", out.status)),
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    run_git(dir, args).ok()
}

/// [`describe`], retried while git fails transiently (another git command
/// holding a lock).
fn describe_retrying(dir: &Path) -> Result<String, String> {
    let mut attempt = 1;
    loop {
        match describe(dir) {
            Err(_) if attempt < 5 => {
                std::thread::sleep(std::time::Duration::from_millis(200 * attempt));
                attempt += 1;
            }
            result => return result,
        }
    }
}

/// The build metadata for the checkout at `dir`: commits since the last
/// `v*` tag, the commit, and whether the tree is dirty. One `git describe`
/// call, so a transient failure fails it whole rather than degrading it.
fn describe(dir: &Path) -> Result<String, String> {
    let described = run_git(
        dir,
        &[
            "describe", "--tags", "--long", "--dirty", "--always", "--match", "v*",
        ],
    )?;
    let (described, dirty) = match described.strip_suffix("-dirty") {
        Some(clean) => (clean.to_string(), true),
        None => (described, false),
    };
    let mut parts = Vec::new();
    if described.contains('-') {
        // `<tag>-<n>-g<sha>`; the tag itself may contain dashes. With no
        // tag, `--always` gives the bare abbreviated sha.
        let mut fields = described.rsplitn(3, '-');
        let malformed = || format!("unexpected `git describe` output: {described}");
        let sha = fields.next().ok_or_else(malformed)?;
        let count = fields.next().ok_or_else(malformed)?;
        parts.push(count.to_string());
        parts.push(sha.to_string());
    } else {
        parts.push(format!("g{described}"));
    }
    if dirty {
        parts.push("dirty".into());
    }
    Ok(parts.join("."))
}

/// Rerun when the checkout's commit or tags move. `HEAD` lives in the
/// worktree's git dir; refs live in the common dir all worktrees share.
fn watch_git(dir: &Path) {
    let (Some(git_dir), Some(common)) = (
        git(dir, &["rev-parse", "--absolute-git-dir"]),
        git(
            dir,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ),
    ) else {
        return;
    };
    let (git_dir, common) = (PathBuf::from(git_dir), PathBuf::from(common));
    let mut watched = vec![
        git_dir.join("HEAD"),
        common.join("packed-refs"),
        common.join("refs/tags"),
    ];
    if let Some(branch) = git(dir, &["symbolic-ref", "-q", "HEAD"]) {
        watched.push(common.join(branch));
    }
    for path in watched.iter().filter(|p| p.exists()) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}
