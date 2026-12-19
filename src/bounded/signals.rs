//! pm's SIGINT, SIGTERM and SIGHUP, whose dispositions are set here and
//! nowhere else, so one user of them never undoes another's: by default
//! the handler kills every running call's group and takes the signal's
//! default action; while a catcher is set ([`catch_signals`]: a hook or
//! host that must outlive a signal to act on it) it hands the signal to the
//! catcher instead, leaving running calls to end as they would. An ignored
//! signal — one pm was started ignoring (`nohup`'s SIGHUP), or SIGHUP once
//! pm kills its own session ([`ignore_hangup`]) — stays ignored, and so
//! inherited by what pm runs, except while a catcher is set.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A signal handler taking `SA_SIGINFO`'s arguments; it may make only
/// async-signal-safe calls.
pub(crate) type Catcher = extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void);

const FATAL: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
const HANGUP: usize = 2;

/// The catcher's address, 0 for none.
static CATCHER: AtomicUsize = AtomicUsize::new(0);
/// Per [`FATAL`] signal, whether it is ignored.
static IGNORED: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
/// Whether the dispositions pm started with are recorded in [`IGNORED`];
/// held while dispositions change.
static RECORDED: Mutex<bool> = Mutex::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Install the handler for running calls, unless it already is.
pub(super) fn guard() {
    if !INSTALLED.load(Ordering::SeqCst) {
        apply(|| {});
    }
}

/// Hand pm's fatal signals to `catcher` until called again with `None`.
pub(crate) fn catch_signals(catcher: Option<Catcher>) {
    apply(|| CATCHER.store(catcher.map_or(0, |c| c as usize), Ordering::SeqCst));
}

/// Ignore SIGHUP from now on, as pm does to outlive the kill of its own
/// tmux session.
pub(crate) fn ignore_hangup() {
    apply(|| IGNORED[HANGUP].store(true, Ordering::SeqCst));
}

/// Make `change`, then set every disposition to match.
fn apply(change: impl FnOnce()) {
    let mut recorded = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    if !*recorded {
        for (signal, ignored) in FATAL.into_iter().zip(&IGNORED) {
            // SAFETY: a zeroed sigaction is a valid out-parameter.
            let was = unsafe {
                let mut current: libc::sigaction = std::mem::zeroed();
                libc::sigaction(signal, std::ptr::null(), &mut current) == 0
                    && current.sa_sigaction == libc::SIG_IGN
            };
            ignored.store(was, Ordering::SeqCst);
        }
        *recorded = true;
    }
    change();
    let catching = CATCHER.load(Ordering::SeqCst) != 0;
    for (signal, ignored) in FATAL.into_iter().zip(&IGNORED) {
        // SAFETY: a zeroed sigaction with an emptied mask and either
        // SIG_IGN or a handler that makes only async-signal-safe calls.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            if ignored.load(Ordering::SeqCst) && !catching {
                action.sa_sigaction = libc::SIG_IGN;
            } else {
                action.sa_sigaction = on_signal as Catcher as libc::sighandler_t;
                action.sa_flags = libc::SA_SIGINFO;
            }
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
    INSTALLED.store(true, Ordering::SeqCst);
}

extern "C" fn on_signal(
    signal: libc::c_int,
    info: *mut libc::siginfo_t,
    context: *mut libc::c_void,
) {
    let catcher = CATCHER.load(Ordering::SeqCst);
    if catcher != 0 {
        // SAFETY: CATCHER only ever holds a `Catcher`'s address.
        let catcher: Catcher = unsafe { std::mem::transmute::<usize, Catcher>(catcher) };
        catcher(signal, info, context);
        return;
    }
    let ignored = FATAL
        .iter()
        .position(|&s| s == signal)
        .is_some_and(|i| IGNORED[i].load(Ordering::SeqCst));
    if ignored {
        return;
    }
    super::kill_running();
    // SAFETY: signal(2) and raise(3) are async-signal-safe; the default
    // action then ends pm as the signal would have.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::{Child, Command, ExitStatus, Stdio};

    const CHILD: &str = "PM_TEST_SIGNALS_CHILD";

    /// Start the ignored test `test` in a process of its own, as
    /// dispositions are process-wide and a forked child could inherit a
    /// lock another test's thread held; with stdout piped, uncaptured.
    pub(crate) fn spawn_child(test: &str) -> Child {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                test,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// Whether this process is a child [`spawn_child`] started.
    pub(crate) fn in_child() -> bool {
        std::env::var_os(CHILD).is_some()
    }

    fn run_child(test: &str) -> ExitStatus {
        spawn_child(&format!("bounded::signals::tests::{test}"))
            .wait()
            .unwrap()
    }

    static CAUGHT: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn count(_: libc::c_int, _: *mut libc::siginfo_t, _: *mut libc::c_void) {
        CAUGHT.fetch_add(1, Ordering::SeqCst);
    }

    fn disposition(signal: libc::c_int) -> libc::sighandler_t {
        // SAFETY: a zeroed sigaction is a valid out-parameter.
        unsafe {
            let mut current: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut current);
            current.sa_sigaction
        }
    }

    fn raise(signal: libc::c_int) {
        // SAFETY: raise(3) runs the handler on this thread before returning.
        unsafe { libc::raise(signal) };
    }

    #[test]
    #[ignore = "run by a_catcher_takes_signals_in_either_order_with_running_calls"]
    fn catcher_then_call() {
        if in_child() {
            catch_signals(Some(count));
            guard();
            raise(libc::SIGTERM);
            assert_eq!(CAUGHT.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    #[ignore = "run by a_catcher_takes_signals_in_either_order_with_running_calls"]
    fn call_then_catcher_then_none() {
        if in_child() {
            guard();
            catch_signals(Some(count));
            raise(libc::SIGTERM);
            assert_eq!(CAUGHT.load(Ordering::SeqCst), 1);
            catch_signals(None);
            raise(libc::SIGTERM);
        }
    }

    #[test]
    fn a_catcher_takes_signals_in_either_order_with_running_calls() {
        assert!(run_child("catcher_then_call").success());
        let released = run_child("call_then_catcher_then_none");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&released),
            Some(libc::SIGTERM),
            "{released:?}"
        );
    }

    #[test]
    #[ignore = "run by an_ignored_hangup_stays_ignored_but_while_caught"]
    fn ignored_hangup() {
        if in_child() {
            // SAFETY: setting a disposition in this process of its own.
            unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
            guard();
            assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
            catch_signals(Some(count));
            assert_ne!(disposition(libc::SIGHUP), libc::SIG_IGN);
            catch_signals(None);
            assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
        }
    }

    #[test]
    #[ignore = "run by an_ignored_hangup_stays_ignored_but_while_caught"]
    fn hangup_ignored_later() {
        if in_child() {
            guard();
            ignore_hangup();
            guard();
            catch_signals(None);
            assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
            assert_ne!(disposition(libc::SIGTERM), libc::SIG_IGN);
        }
    }

    #[test]
    fn an_ignored_hangup_stays_ignored_but_while_caught() {
        assert!(run_child("ignored_hangup").success());
        assert!(run_child("hangup_ignored_later").success());
    }
}
