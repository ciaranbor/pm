//! Writing a script a test then runs. Shared with the sandbox tests
//! (`tests/sandbox`), so it holds no tests.

/// Write `contents` to `path` as an executable script. A child process
/// writes it: a write handle this process held would be inherited by a
/// child another test thread forks, until that child execs, and an exec of
/// the script meanwhile fails on Linux with "Text file busy".
pub fn write_executable(path: &std::path::Path, contents: impl AsRef<[u8]>) {
    use std::io::Write;
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("run sh");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(contents.as_ref())
        .expect("write script");
    assert!(child.wait().unwrap().success(), "write {}", path.display());
}
