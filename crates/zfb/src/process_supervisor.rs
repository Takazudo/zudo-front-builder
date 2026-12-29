//! Supervision for commands that may leave descendants behind.

use anyhow::{Context, Result};
use std::time::Duration;
use tokio::process::Command;

#[derive(Clone, Copy, Debug)]
pub struct SuperviseOptions {
    pub grace: Duration,
}

impl Default for SuperviseOptions {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(5),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExitKind {
    Exited(i32),
    Signaled(i32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SupervisedOutcome {
    pub exit: ExitKind,
    pub forwarded: Option<i32>,
}

#[cfg(unix)]
mod unix {
    use super::*;
    use anyhow::{bail, ensure};
    use std::io;
    use std::os::unix::process::ExitStatusExt as _;
    use tokio::sync::mpsc;
    use tokio::time::{self, Instant};

    pub(super) fn should_handoff_tty(is_tty: bool, is_foreground: bool) -> bool {
        is_tty && is_foreground
    }

    struct ForegroundGuard {
        old_sigttou: libc::sigaction,
    }

    impl ForegroundGuard {
        fn acquire() -> Result<Option<Self>> {
            // SAFETY: isatty and getpgrp inspect process state; tcgetpgrp reads fd 0.
            let eligible = unsafe {
                should_handoff_tty(libc::isatty(0) == 1, libc::tcgetpgrp(0) == libc::getpgrp())
            };
            if !eligible {
                return Ok(None);
            }
            // SAFETY: sigaction is initialized before use and installed for SIGTTOU only.
            unsafe {
                let mut old = std::mem::zeroed();
                let mut ignore: libc::sigaction = std::mem::zeroed();
                ignore.sa_sigaction = libc::SIG_IGN;
                libc::sigemptyset(&mut ignore.sa_mask);
                if libc::sigaction(libc::SIGTTOU, &ignore, &mut old) == -1 {
                    return Err(io::Error::last_os_error()).context("ignore SIGTTOU");
                }
                Ok(Some(Self { old_sigttou: old }))
            }
        }

        fn handoff(&self, pgid: libc::pid_t) -> Result<()> {
            // SAFETY: fd 0 was verified as the foreground controlling tty; pgid is the child group.
            if unsafe { libc::tcsetpgrp(0, pgid) } == -1 {
                return Err(io::Error::last_os_error()).context("give terminal to child group");
            }
            Ok(())
        }
    }

    impl Drop for ForegroundGuard {
        fn drop(&mut self) {
            // SAFETY: restore this process group before restoring SIGTTOU disposition.
            unsafe {
                libc::tcsetpgrp(0, libc::getpgrp());
                libc::sigaction(libc::SIGTTOU, &self.old_sigttou, std::ptr::null_mut());
            }
        }
    }

    fn check_pgid(pgid: libc::pid_t) -> Result<()> {
        // SAFETY: getpgrp only reads the caller's process group.
        let inherited = unsafe { libc::getpgrp() };
        ensure!(
            pgid > 1 && pgid != inherited,
            "unsafe child process group {pgid}"
        );
        Ok(())
    }

    struct ProcessGroupGuard {
        pgid: libc::pid_t,
        active: bool,
    }

    impl Drop for ProcessGroupGuard {
        fn drop(&mut self) {
            if self.active {
                // SAFETY: this pgid was validated against our inherited group at spawn.
                unsafe { libc::kill(-self.pgid, libc::SIGKILL) };
            }
        }
    }

    fn group_signal(pgid: libc::pid_t, sig: i32) -> Result<bool> {
        check_pgid(pgid)?;
        // SAFETY: negative, validated pgid targets only the child's process group.
        let result = unsafe { libc::kill(-pgid, sig) };
        if result == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else if cfg!(target_os = "macos") && sig == 0 && err.raw_os_error() == Some(libc::EPERM) {
            // Darwin reports EPERM when a reaped group has only unsignalable zombies.
            Ok(false)
        } else {
            Err(err).with_context(|| format!("signal child group {pgid} with {sig}"))
        }
    }

    /// How the post-exit descendant sweep ended. `Killed` is forced cleanup and is
    /// never conflated with a group that drained on its own.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) enum SweepOutcome {
        AlreadyEmpty,
        DrainedAfterTerm,
        Killed,
    }

    /// Supervision milestones, reported in order as they happen.
    // Only tests observe milestones; production passes a no-op observer.
    #[cfg_attr(not(test), allow(dead_code))]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) enum Milestone {
        LeaderReaped,
        Swept(SweepOutcome),
    }

    pub(super) async fn supervise_with(
        cmd: Command,
        opts: SuperviseOptions,
        signal_rx: mpsc::UnboundedReceiver<i32>,
    ) -> Result<SupervisedOutcome> {
        supervise_observed(cmd, opts, signal_rx, |_| {}).await
    }

    pub(super) async fn supervise_observed(
        mut cmd: Command,
        opts: SuperviseOptions,
        mut signal_rx: mpsc::UnboundedReceiver<i32>,
        mut observe: impl FnMut(Milestone),
    ) -> Result<SupervisedOutcome> {
        let tty = ForegroundGuard::acquire()?;
        cmd.process_group(0);
        cmd.kill_on_drop(true);
        if tty.is_some() {
            // SAFETY: pre_exec runs in the forked child. Only async-signal-safe libc calls
            // are used: getpid, tcsetpgrp, sigemptyset, and sigaction. No allocation.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::tcsetpgrp(0, libc::getpid()) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    let mut default: libc::sigaction = std::mem::zeroed();
                    default.sa_sigaction = libc::SIG_DFL;
                    libc::sigemptyset(&mut default.sa_mask);
                    if libc::sigaction(libc::SIGTTOU, &default, std::ptr::null_mut()) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut child = cmd.spawn().context("spawn supervised process")?;
        let pgid = match child.id().and_then(|pid| libc::pid_t::try_from(pid).ok()) {
            Some(pgid) => pgid,
            None => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                bail!("supervised process has no valid pid");
            }
        };
        if let Err(err) = check_pgid(pgid) {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(err);
        }
        let mut group_guard = ProcessGroupGuard { pgid, active: true };
        if let Some(tty) = &tty {
            // The child also sets this in pre_exec; the parent's set closes the handoff race.
            if let Err(err) = tty.handoff(pgid) {
                let _ = group_signal(pgid, libc::SIGKILL);
                let _ = child.wait().await;
                return Err(err);
            }
        }

        let mut forwarded = None;
        let mut deadline: Option<Instant> = None;
        let mut escalated = false;
        let mut signals_open = true;
        let status = loop {
            tokio::select! {
                biased;
                signal = signal_rx.recv(), if !escalated && signals_open => {
                    if let Some(sig) = signal {
                        if !matches!(sig, libc::SIGTERM | libc::SIGINT | libc::SIGHUP) {
                            continue;
                        }
                        if forwarded.is_none() {
                            forwarded = Some(sig);
                            group_signal(pgid, sig)?;
                            deadline = Some(Instant::now() + opts.grace);
                        } else {
                            group_signal(pgid, libc::SIGKILL)?;
                            escalated = true;
                        }
                    } else {
                        signals_open = false;
                    }
                }
                status = child.wait() => break status.context("wait for supervised process")?,
                _ = async { time::sleep_until(deadline.expect("armed deadline")).await }, if deadline.is_some() && !escalated => {
                    group_signal(pgid, libc::SIGKILL)?;
                    escalated = true;
                }
            }
        };
        observe(Milestone::LeaderReaped);
        // Restore the terminal as soon as the direct child has been reaped.
        drop(tty);
        // A forwarded signal owns one grace window across child wait and descendant sweep.
        let sweep_deadline = deadline.unwrap_or_else(|| Instant::now() + opts.grace);
        observe(Milestone::Swept(sweep_group(pgid, sweep_deadline).await?));
        group_guard.active = false;
        let exit = if let Some(code) = status.code() {
            ExitKind::Exited(code)
        } else if let Some(sig) = status.signal() {
            ExitKind::Signaled(sig)
        } else {
            bail!("supervised process has neither exit code nor signal")
        };
        Ok(SupervisedOutcome { exit, forwarded })
    }

    async fn sweep_group(pgid: libc::pid_t, deadline: Instant) -> Result<SweepOutcome> {
        // A reaped leader's pgid could theoretically be reused before this probe.
        if !group_signal(pgid, 0)? {
            return Ok(SweepOutcome::AlreadyEmpty);
        }
        group_signal(pgid, libc::SIGTERM)?;
        while Instant::now() < deadline {
            if !group_signal(pgid, 0)? {
                return Ok(SweepOutcome::DrainedAfterTerm);
            }
            time::sleep(
                Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())),
            )
            .await;
        }
        group_signal(pgid, libc::SIGKILL)?;
        Ok(SweepOutcome::Killed)
    }

    struct SignalPump(tokio::task::JoinHandle<()>);

    impl Drop for SignalPump {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    pub(super) async fn supervise(
        cmd: Command,
        opts: SuperviseOptions,
    ) -> Result<SupervisedOutcome> {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).context("register SIGTERM")?;
        let mut int = signal(SignalKind::interrupt()).context("register SIGINT")?;
        let mut hup = signal(SignalKind::hangup()).context("register SIGHUP")?;
        let (tx, rx) = mpsc::unbounded_channel();
        let _pump = SignalPump(tokio::spawn(async move {
            loop {
                let sig = tokio::select! {
                    _ = term.recv() => libc::SIGTERM,
                    _ = int.recv() => libc::SIGINT,
                    _ = hup.recv() => libc::SIGHUP,
                };
                if tx.send(sig).is_err() {
                    break;
                }
            }
        }));
        supervise_with(cmd, opts, rx).await
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs;
        use std::net::TcpListener;
        use std::path::Path;
        use std::process::{Child, Stdio};
        use tokio::sync::mpsc;

        #[test]
        fn foreground_decision() {
            for tty in [false, true] {
                for fg in [false, true] {
                    assert_eq!(should_handoff_tty(tty, fg), tty && fg);
                }
            }
        }

        #[test]
        fn grandchild_helper() {
            let Ok(info) = std::env::var("ZFB_SUPERVISOR_HELPER_INFO") else {
                return;
            };
            if std::env::var_os("ZFB_SUPERVISOR_ACK_TERM").is_some() {
                extern "C" fn ack_term(_: libc::c_int) {
                    const ACK: &[u8] = b"term-ack\n";
                    // SAFETY: write(2) is async-signal-safe; ACK is a static buffer.
                    unsafe { libc::write(2, ACK.as_ptr().cast(), ACK.len()) };
                }
                // SAFETY: the helper is a dedicated child process. The handler survives
                // TERM, so the test observes SIGKILL escalation, and acknowledges the
                // group TERM on fd 2 using only async-signal-safe calls.
                unsafe {
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = ack_term as extern "C" fn(libc::c_int) as usize;
                    action.sa_flags = libc::SA_RESTART;
                    libc::sigemptyset(&mut action.sa_mask);
                    assert_eq!(
                        libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()),
                        0
                    );
                }
            }
            let socket = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = socket.local_addr().unwrap().port();
            let info_path = Path::new(&info);
            let pending = info_path.with_extension("pending");
            fs::write(&pending, format!("{} {port}", std::process::id())).unwrap();
            fs::rename(pending, info_path).unwrap();
            if std::env::var_os("ZFB_SUPERVISOR_READY_ON_STDERR").is_some() {
                // Raw fd 2 bypasses libtest output capture.
                let line = format!("ready {} {port}\n", std::process::id());
                // SAFETY: a plain write of an initialized buffer to this helper's fd 2.
                let written = unsafe { libc::write(2, line.as_ptr().cast(), line.len()) };
                assert_eq!(written, line.len() as isize);
            }
            loop {
                std::thread::park();
            }
        }

        async fn until(mut predicate: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if predicate() {
                    return;
                }
                assert!(Instant::now() < deadline, "condition did not become true");
                time::sleep(Duration::from_millis(10)).await;
            }
        }

        /// Runs blocking observation of real processes. While it runs, the paused
        /// Tokio clock cannot auto-advance, so no supervisor timer fires meanwhile.
        async fn frozen<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
            tokio::task::spawn_blocking(work).await.unwrap()
        }

        /// Line reader over a helper's event pipe. Every wait names its phase and is
        /// bounded by a monotonic deadline. Waits never depend on EOF: on macOS a pipe
        /// write end can leak into a child spawned concurrently by another test.
        struct HelperLines {
            name: &'static str,
            reader: std::io::PipeReader,
            buf: Vec<u8>,
            seen: Vec<String>,
        }

        enum HelperEvent {
            Line(String),
            Eof,
        }

        impl HelperLines {
            fn new(name: &'static str, reader: std::io::PipeReader) -> Self {
                Self {
                    name,
                    reader,
                    buf: Vec::new(),
                    seen: Vec::new(),
                }
            }

            fn next(&mut self, phase: &str, deadline: std::time::Instant) -> HelperEvent {
                use std::io::Read as _;
                use std::os::fd::AsRawFd as _;
                loop {
                    // Checked before accepting even a buffered line: an event is only
                    // credited when it is observed before the deadline.
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    assert!(
                        !remaining.is_zero(),
                        "phase `{phase}` made no progress on {} within its liveness \
                         bound; lines so far: {:?}",
                        self.name,
                        self.seen
                    );
                    if let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = self.buf.drain(..=end).collect();
                        let line = String::from_utf8_lossy(&line[..end]).into_owned();
                        self.seen.push(line.clone());
                        return HelperEvent::Line(line);
                    }
                    let mut pfd = libc::pollfd {
                        fd: self.reader.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
                    // SAFETY: one valid pollfd for a descriptor this struct owns.
                    match unsafe { libc::poll(&mut pfd, 1, timeout_ms) } {
                        // Timeout: the deadline check at the top decides.
                        0 => continue,
                        rc if rc < 0 => {
                            let err = io::Error::last_os_error();
                            assert_eq!(
                                err.kind(),
                                io::ErrorKind::Interrupted,
                                "phase `{phase}`: poll {}: {err}",
                                self.name
                            );
                            continue;
                        }
                        _ => {}
                    }
                    let mut chunk = [0u8; 4096];
                    match self.reader.read(&mut chunk) {
                        Ok(0) if self.buf.is_empty() => return HelperEvent::Eof,
                        Ok(0) => self.buf.push(b'\n'),
                        Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                        Err(err) => panic!("phase `{phase}`: read {}: {err}", self.name),
                    }
                }
            }

            fn line_with<T>(
                &mut self,
                phase: &str,
                deadline: std::time::Instant,
                mut parse: impl FnMut(&str) -> Option<T>,
            ) -> T {
                loop {
                    match self.next(phase, deadline) {
                        HelperEvent::Line(line) => {
                            if let Some(value) = parse(&line) {
                                return value;
                            }
                        }
                        HelperEvent::Eof => panic!(
                            "phase `{phase}`: {} closed early; lines so far: {:?}",
                            self.name, self.seen
                        ),
                    }
                }
            }
        }

        fn process_gone(pid: i32) -> bool {
            // SAFETY: kill(pid, 0) only probes existence, and the pid comes from our helper.
            let result = unsafe { libc::kill(pid, 0) };
            result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        }

        /// `commands::check` PATH tests replace the process PATH with a temp
        /// dir. Resolve the shell absolutely and give children a PATH that
        /// still contains `sleep`, so those tests cannot starve these helpers.
        const TEST_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

        fn sh_std() -> std::process::Command {
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.env("PATH", TEST_PATH);
            cmd
        }

        fn sh_tokio() -> Command {
            let mut cmd = Command::new("/bin/sh");
            cmd.env("PATH", TEST_PATH);
            cmd
        }

        struct Unrelated(Child);
        impl Unrelated {
            fn new() -> Self {
                use std::os::unix::process::CommandExt;
                let mut cmd = sh_std();
                cmd.args(["-c", "exec sleep 60"])
                    .process_group(0)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                Self(cmd.spawn().unwrap())
            }
            fn alive(&mut self) -> bool {
                self.0.try_wait().unwrap().is_none()
            }
        }
        impl Drop for Unrelated {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        fn helper_command(info: &Path, mode: &str) -> Command {
            let exe = std::env::current_exe().unwrap();
            let mut cmd = sh_tokio();
            let script = match mode {
                "wait" => {
                    r#""$1" --exact process_supervisor::unix::tests::grandchild_helper & wait"#
                }
                "ignore" => {
                    r#"trap '' TERM; "$1" --exact process_supervisor::unix::tests::grandchild_helper & wait"#
                }
                "leave" => {
                    r#""$1" --exact process_supervisor::unix::tests::grandchild_helper & while [ ! -s "$ZFB_SUPERVISOR_HELPER_INFO" ]; do sleep .01; done; exit 0"#
                }
                "near_deadline" => {
                    // #5048: the shell ignores TERM, so its read builtin is never
                    // interrupted. On macOS /bin/sh (bash 3.2), a TERM trap that interrupts
                    // `read` can drop a byte of the next line ("exit" arrives as "exi"),
                    // which left the shell waiting for SIGKILL. The TERM-surviving
                    // grandchild acknowledges the group TERM instead: kill(-pgid) signals
                    // every member at once. Builtin read does not poll.
                    r#"
                        trap '' TERM
                        printf 'leader %s\n' "$$" >&2
                        "$1" --exact process_supervisor::unix::tests::grandchild_helper &
                        while :; do
                            if IFS= read -r request && [ "$request" = exit ]; then
                                printf 'exit-ack\n' >&2
                                exit 0
                            fi
                        done
                    "#
                }
                _ => unreachable!(),
            };
            cmd.args(["-c", script, "sh"])
                .arg(exe)
                .env("ZFB_SUPERVISOR_HELPER_INFO", info)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd
        }

        fn controlled_helper_command(info: &Path) -> (Command, std::os::unix::net::UnixStream) {
            let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
            let mut cmd = helper_command(info, "near_deadline");
            let reader: std::os::fd::OwnedFd = reader.into();
            cmd.stdin(Stdio::from(reader));
            cmd.env("ZFB_SUPERVISOR_ACK_TERM", "1");
            // Keep the writer alive through the supervisor outcome: EOF is not an exit
            // command, and the shell deliberately retries failed/interrupted reads.
            (cmd, writer)
        }

        async fn tree_case(
            sig: Option<i32>,
            mode: &str,
            second: bool,
            queued: bool,
        ) -> SupervisedOutcome {
            let dir = tempfile::tempdir().unwrap();
            let info = dir.path().join("helper.info");
            let mut unrelated = Unrelated::new();
            let (tx, rx) = mpsc::unbounded_channel();
            if queued {
                tx.send(sig.unwrap()).unwrap();
            }
            let grace = if second {
                Duration::from_secs(30)
            } else {
                Duration::from_millis(200)
            };
            let (cmd, mut exit_control) = if mode == "near_deadline" {
                let (cmd, writer) = controlled_helper_command(&info);
                (cmd, Some(writer))
            } else {
                (helper_command(&info, mode), None)
            };
            let task = tokio::spawn(supervise_with(cmd, SuperviseOptions { grace }, rx));
            until(|| info.exists()).await;
            let data = fs::read_to_string(&info).unwrap();
            let mut fields = data.split_whitespace();
            let pid: i32 = fields.next().unwrap().parse().unwrap();
            let port: u16 = fields.next().unwrap().parse().unwrap();
            if let Some(writer) = &mut exit_control {
                // Send only after readiness so an incorrectly accepted line fails the
                // exit-status assertion, rather than racing grandchild startup.
                std::io::Write::write_all(writer, b"\nnot-exit\n").unwrap();
            }
            if let Some(sig) = sig {
                if !queued {
                    tx.send(sig).unwrap();
                }
                if second {
                    tx.send(sig).unwrap();
                }
            }
            let outcome = time::timeout(Duration::from_secs(5), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            until(|| process_gone(pid)).await;
            assert!(
                TcpListener::bind(("127.0.0.1", port)).is_ok(),
                "port still held"
            );
            assert!(unrelated.alive(), "unrelated process group was signaled");
            outcome
        }

        #[tokio::test]
        async fn forwarded_term() {
            let result = tree_case(Some(libc::SIGTERM), "wait", false, false).await;
            assert_eq!(result.forwarded, Some(libc::SIGTERM));
        }
        #[tokio::test]
        async fn forwarded_int() {
            let result = tree_case(Some(libc::SIGINT), "wait", false, false).await;
            assert_eq!(result.forwarded, Some(libc::SIGINT));
        }
        #[tokio::test]
        async fn forwarded_hup() {
            let result = tree_case(Some(libc::SIGHUP), "wait", false, false).await;
            assert_eq!(result.forwarded, Some(libc::SIGHUP));
        }
        #[tokio::test]
        async fn escalates_after_grace() {
            let result = tree_case(Some(libc::SIGTERM), "ignore", false, false).await;
            assert_eq!(
                result,
                SupervisedOutcome {
                    exit: ExitKind::Signaled(libc::SIGKILL),
                    forwarded: Some(libc::SIGTERM)
                }
            );
        }
        #[tokio::test]
        async fn repeated_signal_escalates_immediately() {
            let start = Instant::now();
            let result = tree_case(Some(libc::SIGTERM), "ignore", true, false).await;
            assert_eq!(result.exit, ExitKind::Signaled(libc::SIGKILL));
            assert!(start.elapsed() < Duration::from_secs(5));
        }
        #[tokio::test]
        async fn controlled_helper_requires_an_explicit_exit_command() {
            let result = tree_case(Some(libc::SIGTERM), "near_deadline", false, false).await;
            assert_eq!(result.exit, ExitKind::Signaled(libc::SIGKILL));
            assert_eq!(result.forwarded, Some(libc::SIGTERM));
        }
        #[tokio::test]
        async fn descendant_sweep_uses_remaining_signal_grace() {
            // #4653: use an explicit exit command instead of exit-marker filesystem polling in
            // the timed phase. Preserve the reviewed grace and exit window unchanged.
            const GRACE: Duration = Duration::from_secs(6);
            const EXIT_WINDOW: Duration = Duration::from_secs(3);
            const ACK_BOUND: Duration = Duration::from_millis(1500);
            // #5048: liveness guardrail for each real-process phase, not an assertion. It is
            // the whole budget an unfrozen supervisor would give this scenario (TERM
            // acknowledgement, then the full grace window, then the exit window), so a
            // phase that exceeds it would have failed the product contract anyway.
            const LIVENESS: Duration = Duration::from_millis(
                (ACK_BOUND.as_millis() + GRACE.as_millis() + EXIT_WINDOW.as_millis()) as u64,
            );
            let release_at = GRACE - EXIT_WINDOW;
            // Preserve the cutoff halfway between the original ACK plus grace budget
            // and a restarted grace window measured from the exit command.
            let correct_by = ACK_BOUND + GRACE;
            let restarted_from = release_at + GRACE;
            let restart_bound = (correct_by + restarted_from) / 2;
            let phase_deadline = || std::time::Instant::now() + LIVENESS;

            let dir = tempfile::tempdir().unwrap();
            let info = dir.path().join("helper.info");
            let mut unrelated = Unrelated::new();
            let (mut cmd, mut exit_writer) = controlled_helper_command(&info);
            // Shell and grandchild report readiness, the TERM acknowledgement and the
            // accepted exit command on stderr; the supervisor reports its own reap.
            let (events_reader, events_writer) = std::io::pipe().unwrap();
            cmd.stderr(Stdio::from(events_writer))
                .env("ZFB_SUPERVISOR_READY_ON_STDERR", "1");
            let mut shell = HelperLines::new("helper stderr", events_reader);
            let (milestone_tx, milestones) = std::sync::mpsc::channel();
            let (tx, rx) = mpsc::unbounded_channel();
            let task = tokio::spawn(supervise_observed(
                cmd,
                SuperviseOptions { grace: GRACE },
                rx,
                move |milestone| {
                    let _ = milestone_tx.send(milestone);
                },
            ));

            let (mut shell, leader_pid, pid, port) = frozen(move || {
                let deadline = phase_deadline();
                let leader_pid: i32 = shell.line_with("shell readiness", deadline, |line| {
                    line.strip_prefix("leader ").map(|pid| pid.parse().unwrap())
                });
                let (pid, port): (i32, u16) =
                    shell.line_with("grandchild readiness", deadline, |line| {
                        let mut fields = line.strip_prefix("ready ")?.split_whitespace();
                        Some((
                            fields.next().unwrap().parse().unwrap(),
                            fields.next().unwrap().parse().unwrap(),
                        ))
                    });
                (shell, leader_pid, pid, port)
            })
            .await;

            time::pause();
            let started = Instant::now();
            let (mut shell, ack_elapsed) = frozen(move || {
                let ack_started = std::time::Instant::now();
                tx.send(libc::SIGTERM).unwrap();
                shell.line_with("TERM acknowledgement", phase_deadline(), |line| {
                    (line == "term-ack").then_some(())
                });
                (shell, ack_started.elapsed())
            })
            .await;
            assert!(
                ack_elapsed < ACK_BOUND,
                "TERM acknowledgement was delayed: {ack_elapsed:?} >= {ACK_BOUND:?}"
            );
            time::advance(release_at).await;
            // Keep time frozen from the exit command until the supervisor has reaped the
            // real shell, so no grace timer can fire while the shell is exiting.
            let milestones = frozen(move || {
                std::io::Write::write_all(&mut exit_writer, b"exit\n").unwrap();
                shell.line_with("explicit exit delivery", phase_deadline(), |line| {
                    (line == "exit-ack").then_some(())
                });
                let reaped = milestones
                    .recv_timeout(LIVENESS)
                    .expect("phase `child.wait completion`: supervisor did not reap the shell");
                assert_eq!(reaped, Milestone::LeaderReaped);
                drop(exit_writer);
                milestones
            })
            .await;
            assert_eq!(started.elapsed(), release_at);
            assert!(
                process_gone(leader_pid),
                "reaped shell is still visible as a process"
            );
            assert_eq!(
                TcpListener::bind(("127.0.0.1", port)).unwrap_err().kind(),
                io::ErrorKind::AddrInUse,
                "grandchild should still hold the port when the shell exits"
            );
            // Let the sweep timers run on the paused clock. The timeout outlasts a
            // restarted window so the regression reaches the assertion below (#4653).
            let result = time::timeout(
                EXIT_WINDOW + ACK_BOUND + GRACE + Duration::from_secs(1),
                task,
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap();
            assert_eq!(result.exit, ExitKind::Exited(0));
            assert_eq!(result.forwarded, Some(libc::SIGTERM));
            assert!(
                started.elapsed() < restart_bound,
                "grace window restarted after child exit"
            );
            // The grandchild ignores TERM, so ending the sweep needs forced cleanup.
            assert_eq!(
                milestones.try_recv(),
                Ok(Milestone::Swept(SweepOutcome::Killed))
            );
            frozen(move || {
                // The killed grandchild is an orphan reaped by init, which gives this
                // process no exit event, so only this untimed phase polls.
                let deadline = phase_deadline();
                loop {
                    let gone = process_gone(pid);
                    assert!(
                        std::time::Instant::now() < deadline,
                        "phase `descendant cleanup`: grandchild {pid} did not disappear"
                    );
                    if gone {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
            .await;
            assert!(
                TcpListener::bind(("127.0.0.1", port)).is_ok(),
                "phase `port release`: port still held"
            );
            assert!(unrelated.alive(), "unrelated process group was signaled");
        }

        #[tokio::test]
        async fn queued_signal_is_forwarded() {
            let mut unrelated = Unrelated::new();
            let mut cmd = sh_tokio();
            cmd.args(["-c", "exec sleep 60"]);
            let (tx, rx) = mpsc::unbounded_channel();
            tx.send(libc::SIGTERM).unwrap();
            let result = time::timeout(
                Duration::from_secs(5),
                supervise_with(
                    cmd,
                    SuperviseOptions {
                        grace: Duration::from_millis(200),
                    },
                    rx,
                ),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(result.forwarded, Some(libc::SIGTERM));
            assert!(unrelated.alive());
        }
        #[tokio::test]
        async fn sweeps_leftover_grandchild() {
            let result = tree_case(None, "leave", false, false).await;
            assert_eq!(
                result,
                SupervisedOutcome {
                    exit: ExitKind::Exited(0),
                    forwarded: None
                }
            );
        }
        #[tokio::test]
        async fn exits_without_signal() {
            let mut unrelated = Unrelated::new();
            for code in [0, 3] {
                let mut cmd = sh_tokio();
                cmd.args(["-c", &format!("exit {code}")]);
                let (_tx, rx) = mpsc::unbounded_channel();
                let result = supervise_with(cmd, SuperviseOptions::default(), rx)
                    .await
                    .unwrap();
                assert_eq!(
                    result,
                    SupervisedOutcome {
                        exit: ExitKind::Exited(code),
                        forwarded: None
                    }
                );
                assert!(unrelated.alive());
            }
        }
    }
}

#[cfg(unix)]
pub async fn supervise(cmd: Command, opts: SuperviseOptions) -> Result<SupervisedOutcome> {
    unix::supervise(cmd, opts).await
}

#[cfg(not(unix))]
pub async fn supervise(mut cmd: Command, _opts: SuperviseOptions) -> Result<SupervisedOutcome> {
    // Windows process-tree cleanup needs a separate Job Object follow-up.
    let status = cmd
        .spawn()
        .context("spawn supervised process")?
        .wait()
        .await
        .context("wait for supervised process")?;
    Ok(SupervisedOutcome {
        exit: ExitKind::Exited(status.code().unwrap_or(1)),
        forwarded: None,
    })
}
