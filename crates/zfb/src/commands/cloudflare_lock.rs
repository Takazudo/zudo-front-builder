//! The lock that `zfb build` and `zfb-adapter-cloudflare package`
//! (`packages/zfb-adapter-cloudflare/src/packaging-lock.mjs`) share over
//! `.cloudflare/output`. Both sides must follow the same rule, so keep this
//! module and the JS one in step.
//!
//! The lock is a directory holding `owner.json` (`pid`, `host`,
//! `pidNamespace`, `tool`, `token`). A later run takes it over only when the
//! owner is certainly gone: same host, same PID namespace, and the process no
//! longer exists. Anything else (another machine or container, a live or
//! reused PID, a missing or unreadable owner such as a lock left by zfb 10.1.0)
//! stops with the lock path and how to remove it. A takeover is serialized by
//! a second directory, `<lock>.takeover`, so two runs cannot both take the same
//! lock.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub(crate) const OWNER_FILE: &str = "owner.json";
/// Marks a staging directory kept as the only copy of a previous output.
pub(crate) const PRESERVED_MARKER: &str = ".zfb-preserved";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Identity {
    pub(crate) pid: u32,
    pub(crate) host: String,
    pub(crate) pid_namespace: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    pid: u32,
    host: String,
    #[serde(default)]
    pid_namespace: Option<String>,
    #[serde(default)]
    tool: String,
    token: String,
    /// Set only in a staging directory's own owner file: the output it
    /// publishes to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    destination: Option<String>,
}

impl Identity {
    pub(crate) fn current() -> Self {
        Self {
            pid: std::process::id(),
            host: hostname(),
            pid_namespace: pid_namespace(),
        }
    }
}

/// Linux only: two containers on one host can share a hostname but not a PID
/// namespace, and a PID means nothing outside its namespace.
fn pid_namespace() -> Option<String> {
    std::fs::read_link("/proc/self/ns/pid")
        .ok()
        .map(|link| link.to_string_lossy().into_owned())
}

#[cfg(unix)]
fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its whole length.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

#[cfg(windows)]
fn hostname() -> String {
    win::dns_hostname().unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ProcessState {
    Alive,
    Dead,
    Unknown,
}

#[cfg(unix)]
pub(crate) fn process_state(pid: u32) -> ProcessState {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return ProcessState::Unknown;
    };
    if pid <= 0 {
        return ProcessState::Unknown;
    }
    // SAFETY: signal 0 only checks that the process exists.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return ProcessState::Alive;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => ProcessState::Dead,
        Some(libc::EPERM) => ProcessState::Alive,
        _ => ProcessState::Unknown,
    }
}

#[cfg(windows)]
pub(crate) fn process_state(pid: u32) -> ProcessState {
    win::process_state(pid)
}

/// Minimal kernel32 bindings, so the lock needs no new dependency. kernel32 is
/// linked into every Windows binary.
#[cfg(windows)]
mod win {
    use super::ProcessState;

    type Handle = *mut core::ffi::c_void;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_INVALID_PARAMETER: u32 = 87;
    const COMPUTER_NAME_DNS_HOSTNAME: i32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetLastError() -> u32;
        fn GetComputerNameExW(kind: i32, buffer: *mut u16, size: *mut u32) -> i32;
    }

    pub(super) fn process_state(pid: u32) -> ProcessState {
        if pid == 0 {
            return ProcessState::Unknown;
        }
        // SAFETY: plain Win32 calls; the handle is closed before returning.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return match GetLastError() {
                    ERROR_INVALID_PARAMETER => ProcessState::Dead,
                    ERROR_ACCESS_DENIED => ProcessState::Alive,
                    _ => ProcessState::Unknown,
                };
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            if ok == 0 {
                ProcessState::Unknown
            } else if code == STILL_ACTIVE {
                // A process that exits with 259 also reads as alive; that
                // only ever refuses a takeover.
                ProcessState::Alive
            } else {
                ProcessState::Dead
            }
        }
    }

    pub(super) fn dns_hostname() -> Option<String> {
        let mut buf = [0u16; 256];
        let mut size = buf.len() as u32;
        // SAFETY: `size` holds the buffer length in UTF-16 units.
        let ok =
            unsafe { GetComputerNameExW(COMPUTER_NAME_DNS_HOSTNAME, buf.as_mut_ptr(), &mut size) };
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..size as usize]))
    }
}

#[derive(Debug)]
enum OwnerStatus {
    Unknown,
    Elsewhere(Owner),
    Alive(Owner),
    Dead(Owner),
}

fn read_owner(dir: &Path) -> Option<Owner> {
    let text = std::fs::read_to_string(dir.join(OWNER_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn owner_status(dir: &Path, me: &Identity) -> OwnerStatus {
    let Some(owner) = read_owner(dir) else {
        return OwnerStatus::Unknown;
    };
    if !owner.host.eq_ignore_ascii_case(&me.host) || owner.pid_namespace != me.pid_namespace {
        return OwnerStatus::Elsewhere(owner);
    }
    match process_state(owner.pid) {
        ProcessState::Dead => OwnerStatus::Dead(owner),
        ProcessState::Alive => OwnerStatus::Alive(owner),
        ProcessState::Unknown => OwnerStatus::Unknown,
    }
}

fn locked_message(lock: &Path, status: &OwnerStatus) -> String {
    let lock = lock.display();
    let removal = format!("If no zfb build or package is running, remove {lock}");
    match status {
        OwnerStatus::Alive(owner) => format!(
            "Cloudflare output is locked by {} (process {}) at {lock}. Wait for it to finish. {removal}.",
            owner.tool, owner.pid
        ),
        OwnerStatus::Elsewhere(owner) => format!(
            "Cloudflare output is locked by {} (process {} on {}, another machine or container) at {lock}. {removal}.",
            owner.tool, owner.pid, owner.host
        ),
        _ => format!(
            "Cloudflare output is locked at {lock} by a run that is starting, by a process zfb cannot check, or by zfb 10.1.0 or earlier. {removal}."
        ),
    }
}

fn new_token() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{}-{nanos:x}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

fn write_owner(dir: &Path, tool: &str, me: &Identity) -> Result<String> {
    write_owner_with(dir, tool, me, None)
}

fn write_owner_with(
    dir: &Path,
    tool: &str,
    me: &Identity,
    destination: Option<&Path>,
) -> Result<String> {
    let token = new_token();
    let owner = Owner {
        pid: me.pid,
        host: me.host.clone(),
        pid_namespace: me.pid_namespace.clone(),
        tool: tool.to_string(),
        token: token.clone(),
        destination: destination.and_then(Path::to_str).map(str::to_string),
    };
    let temporary = dir.join(format!("{OWNER_FILE}.{token}.tmp"));
    std::fs::write(&temporary, serde_json::to_vec(&owner)?)
        .with_context(|| format!("writing {}", temporary.display()))?;
    std::fs::rename(&temporary, dir.join(OWNER_FILE))
        .with_context(|| format!("writing the owner of {}", dir.display()))?;
    Ok(token)
}

/// A lock this run created but could not record (a full disk, say) would
/// block every later run as an unknown owner, so remove it before failing.
fn write_owner_or_remove(lock: &Path, tool: &str, me: &Identity) -> Result<String> {
    write_owner(lock, tool, me).inspect_err(|_| {
        let _ = std::fs::remove_dir_all(lock);
    })
}

fn create(dir: &Path) -> Result<bool> {
    match std::fs::create_dir(dir) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e).with_context(|| format!("creating {}", dir.display())),
    }
}

fn takeover_path(lock: &Path) -> PathBuf {
    let mut name = lock.file_name().unwrap_or_default().to_os_string();
    name.push(".takeover");
    lock.with_file_name(name)
}

fn take_over(lock: &Path, stale_token: &str, tool: &str, me: &Identity) -> Result<String> {
    let takeover = takeover_path(lock);
    if !create(&takeover)? {
        anyhow::bail!(
            "Another run is taking over the stale Cloudflare lock at {}. Try again. If no zfb build or package is running, remove {}.",
            lock.display(),
            takeover.display()
        );
    }
    let result = (|| {
        write_owner(&takeover, tool, me)?;
        let current = owner_status(lock, me);
        match &current {
            OwnerStatus::Dead(owner) if owner.token == stale_token => {}
            _ => anyhow::bail!(locked_message(lock, &current)),
        }
        std::fs::remove_dir_all(lock)
            .with_context(|| format!("removing the stale lock {}", lock.display()))?;
        if !create(lock)? {
            anyhow::bail!(locked_message(lock, &owner_status(lock, me)));
        }
        write_owner_or_remove(lock, tool, me)
    })();
    let _ = std::fs::remove_dir_all(&takeover);
    result
}

/// A held lock. Dropping it removes the lock while it still records this run.
#[derive(Debug)]
pub(crate) struct CloudflareLock {
    path: PathBuf,
    token: String,
    took_over: bool,
}

impl CloudflareLock {
    /// Acquire the lock directory `path` for `tool`, taking over a lock whose
    /// owner is certainly gone.
    pub(crate) fn acquire(path: &Path, tool: &str) -> Result<Self> {
        Self::acquire_as(path, tool, &Identity::current())
    }

    pub(crate) fn acquire_as(path: &Path, tool: &str, me: &Identity) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        if create(path)? {
            let token = write_owner_or_remove(path, tool, me)?;
            return Ok(Self {
                path: path.to_path_buf(),
                token,
                took_over: false,
            });
        }
        let status = owner_status(path, me);
        let OwnerStatus::Dead(owner) = &status else {
            anyhow::bail!(locked_message(path, &status));
        };
        let token = take_over(path, &owner.token, tool, me)?;
        Ok(Self {
            path: path.to_path_buf(),
            token,
            took_over: true,
        })
    }

    pub(crate) fn took_over(&self) -> bool {
        self.took_over
    }
}

impl Drop for CloudflareLock {
    fn drop(&mut self) {
        if read_owner(&self.path).is_some_and(|owner| owner.token == self.token) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Record this run in its staging directory `stage`, which publishes to
/// `destination`. Another project can share the directory that holds `stage`
/// (two `outDir`s with one parent), so its cleanup goes by this record, not by
/// the project lock.
pub(crate) fn write_stage_owner(stage: &Path, destination: &Path) -> Result<()> {
    write_owner_with(stage, "zfb build", &Identity::current(), Some(destination)).map(|_| ())
}

/// Which staging directories a cleanup may touch.
pub(crate) enum StageScope<'a> {
    /// Created only under the held lock, so every one belongs to a dead
    /// holder; each publishes to `destination`.
    HeldLock { destination: &'a Path },
    /// In a directory other projects may share: only a stage whose own owner
    /// file names a certainly dead owner, publishing to a sibling of the
    /// stage. A stage whose owner cannot be read (one starting now, or one
    /// left by zfb 10.1.0) is left alone.
    RecordedOwner,
}

#[derive(Debug, Default)]
pub(crate) struct StageCleanup {
    pub(crate) removed: Vec<PathBuf>,
    pub(crate) restored: Vec<PathBuf>,
    pub(crate) warnings: Vec<String>,
}

/// Clean up staging directories left by runs that died. Call only while
/// holding the lock.
///
/// A run killed while publishing can leave its destination missing with the
/// previous output only in the stage's `previous`; that copy is moved back
/// first. A directory preserved as the only copy of a previous output (it
/// holds [`PRESERVED_MARKER`]) is otherwise kept. A directory that cannot be
/// restored or removed is reported in `warnings` and left in place, so a
/// cleanup failure never stops the build.
pub(crate) fn clean_stale_stages(
    parent: &Path,
    prefix: &str,
    scope: StageScope<'_>,
) -> StageCleanup {
    clean_stale_stages_as(parent, prefix, scope, &Identity::current())
}

fn clean_stale_stages_as(
    parent: &Path,
    prefix: &str,
    scope: StageScope<'_>,
    me: &Identity,
) -> StageCleanup {
    let mut result = StageCleanup::default();
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return result,
        Err(e) => {
            result.warnings.push(format!(
                "could not read {} to remove left-over staging directories: {e}",
                parent.display()
            ));
            return result;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(prefix)
            || !entry.file_type().is_ok_and(|t| t.is_dir())
        {
            continue;
        }
        let dir = entry.path();
        let destination = match &scope {
            StageScope::HeldLock { destination } => Some(destination.to_path_buf()),
            StageScope::RecordedOwner => {
                let OwnerStatus::Dead(owner) = owner_status(&dir, me) else {
                    continue;
                };
                owner
                    .destination
                    .map(PathBuf::from)
                    .filter(|d| d.parent() == Some(parent))
            }
        };
        if let Err(error) = clean_stage(&dir, destination.as_deref(), &mut result) {
            result
                .warnings
                .push(format!("left {} in place: {error:#}", dir.display()));
        }
    }
    result
}

fn clean_stage(dir: &Path, destination: Option<&Path>, result: &mut StageCleanup) -> Result<()> {
    let previous = dir.join("previous");
    let mut restored = false;
    if exists(&previous)? {
        let Some(destination) = destination else {
            anyhow::bail!("it holds a previous output whose destination is unknown");
        };
        if !exists(destination)? {
            std::fs::rename(&previous, destination).with_context(|| {
                format!("restoring the previous output to {}", destination.display())
            })?;
            result.restored.push(destination.to_path_buf());
            restored = true;
        }
    }
    if !restored && exists(&dir.join(PRESERVED_MARKER))? {
        return Ok(());
    }
    std::fs::remove_dir_all(dir).context("removing it")?;
    result.removed.push(dir.to_path_buf());
    Ok(())
}

fn exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exited_pid() -> u32 {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    fn write_lock(lock: &Path, owner: serde_json::Value) {
        std::fs::create_dir(lock).unwrap();
        std::fs::write(lock.join(OWNER_FILE), owner.to_string()).unwrap();
    }

    fn owner_json(me: &Identity, pid: u32, token: &str) -> serde_json::Value {
        serde_json::json!({
            "pid": pid, "host": me.host, "pidNamespace": me.pid_namespace,
            "tool": "zfb-adapter-cloudflare package", "token": token,
        })
    }

    #[test]
    fn creates_the_lock_and_removes_it_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".cloudflare/output/.zfb-packaging");
        let lock = CloudflareLock::acquire(&path, "zfb build").unwrap();
        assert!(!lock.took_over());
        let owner = read_owner(&path).unwrap();
        assert_eq!(owner.pid, std::process::id());
        assert_eq!(owner.tool, "zfb build");
        drop(lock);
        assert!(!path.exists());
    }

    #[test]
    fn takes_over_a_lock_whose_owner_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".zfb-packaging");
        let me = Identity::current();
        write_lock(&path, owner_json(&me, exited_pid(), "dead"));
        let lock = CloudflareLock::acquire(&path, "zfb build").unwrap();
        assert!(lock.took_over());
        assert_eq!(read_owner(&path).unwrap().pid, std::process::id());
        assert!(!takeover_path(&path).exists());
    }

    #[test]
    fn stops_with_the_path_when_the_owner_is_alive() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".zfb-packaging");
        let me = Identity::current();
        write_lock(&path, owner_json(&me, std::process::id(), "live"));
        let error = CloudflareLock::acquire(&path, "zfb build")
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            format!(
                "Cloudflare output is locked by zfb-adapter-cloudflare package (process {}) at {p}. Wait for it to finish. If no zfb build or package is running, remove {p}.",
                std::process::id(),
                p = path.display()
            )
        );
    }

    #[test]
    fn never_takes_over_from_another_machine_or_container() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".zfb-packaging");
        let me = Identity::current();
        let mut other_host = owner_json(&me, exited_pid(), "x");
        other_host["host"] = format!("{}-other", me.host).into();
        write_lock(&path, other_host);
        let error = CloudflareLock::acquire(&path, "zfb build")
            .unwrap_err()
            .to_string();
        assert!(error.contains("another machine or container"), "{error}");
        std::fs::remove_dir_all(&path).unwrap();
        let mut other_namespace = owner_json(&me, exited_pid(), "x");
        other_namespace["pidNamespace"] = "pid:[1]".into();
        write_lock(&path, other_namespace);
        let error = CloudflareLock::acquire(&path, "zfb build")
            .unwrap_err()
            .to_string();
        assert!(error.contains("another machine or container"), "{error}");
    }

    #[test]
    fn never_takes_over_a_lock_without_a_readable_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".zfb-packaging");
        std::fs::create_dir(&path).unwrap();
        let error = CloudflareLock::acquire(&path, "zfb build")
            .unwrap_err()
            .to_string();
        assert!(
            error.ends_with(&format!(
                "zfb 10.1.0 or earlier. If no zfb build or package is running, remove {}.",
                path.display()
            )),
            "{error}"
        );
    }

    #[test]
    fn does_not_remove_a_lock_taken_over_since() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".zfb-packaging");
        let lock = CloudflareLock::acquire(&path, "zfb build").unwrap();
        let me = Identity::current();
        std::fs::write(
            path.join(OWNER_FILE),
            owner_json(&me, std::process::id(), "other").to_string(),
        )
        .unwrap();
        drop(lock);
        assert!(path.exists());
    }

    #[test]
    fn exactly_one_of_several_concurrent_runs_takes_over() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".zfb-packaging");
        let me = Identity::current();
        write_lock(&path, owner_json(&me, exited_pid(), "dead"));
        let barrier = std::sync::Barrier::new(8);
        let results: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        CloudflareLock::acquire(&path, "zfb build")
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let won = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(won, 1, "{results:?}");
        for error in results.iter().filter_map(|r| r.as_ref().err()) {
            let error = error.to_string();
            assert!(error.contains("remove "), "{error}");
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn stage_with_owner(stage: &Path, me: &Identity, pid: u32, destination: &Path) {
        std::fs::create_dir(stage).unwrap();
        let mut owner = owner_json(me, pid, "stage");
        owner["destination"] = destination.to_str().unwrap().into();
        std::fs::write(stage.join(OWNER_FILE), owner.to_string()).unwrap();
    }

    #[test]
    fn under_the_held_lock_removes_left_over_stages_and_keeps_preserved_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path();
        std::fs::create_dir(parent.join(".zfb-stage-dead")).unwrap();
        std::fs::create_dir(parent.join(".zfb-stage-kept")).unwrap();
        std::fs::write(parent.join(".zfb-stage-kept").join(PRESERVED_MARKER), "").unwrap();
        std::fs::create_dir(parent.join("v1")).unwrap();
        let destination = parent.join("v1");
        let result = clean_stale_stages(
            parent,
            ".zfb-stage-",
            StageScope::HeldLock {
                destination: &destination,
            },
        );
        assert_eq!(names(parent), [".zfb-stage-kept", "v1"]);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    }

    #[test]
    fn a_shared_parent_keeps_the_running_stage_of_another_project() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path();
        let me = Identity::current();
        // Two projects with `outDir`s `../dist/site-a` and `../dist/site-b`.
        stage_with_owner(
            &parent.join(".zfb-cloudflare-stage-running"),
            &me,
            std::process::id(),
            &parent.join("site-b"),
        );
        stage_with_owner(
            &parent.join(".zfb-cloudflare-stage-dead"),
            &me,
            exited_pid(),
            &parent.join("site-a"),
        );
        // Starting now, or left by zfb 10.1.0: no owner to check.
        std::fs::create_dir(parent.join(".zfb-cloudflare-stage-unknown")).unwrap();
        let other_host = Identity {
            host: format!("{}-elsewhere", me.host),
            ..me.clone()
        };
        stage_with_owner(
            &parent.join(".zfb-cloudflare-stage-elsewhere"),
            &other_host,
            exited_pid(),
            &parent.join("site-c"),
        );
        let result = clean_stale_stages_as(
            parent,
            ".zfb-cloudflare-stage-",
            StageScope::RecordedOwner,
            &me,
        );
        assert_eq!(
            names(parent),
            [
                ".zfb-cloudflare-stage-elsewhere",
                ".zfb-cloudflare-stage-running",
                ".zfb-cloudflare-stage-unknown",
            ]
        );
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    }

    #[test]
    fn moves_the_only_copy_of_the_previous_output_back_before_removing_its_stage() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path();
        let me = Identity::current();
        // Killed between moving `dist` aside and moving the new output in.
        let stage = parent.join(".zfb-cloudflare-stage-killed");
        stage_with_owner(&stage, &me, exited_pid(), &parent.join("dist"));
        std::fs::create_dir(stage.join("previous")).unwrap();
        std::fs::write(stage.join("previous/index.html"), "previous").unwrap();
        let result = clean_stale_stages_as(
            parent,
            ".zfb-cloudflare-stage-",
            StageScope::RecordedOwner,
            &me,
        );
        assert_eq!(
            std::fs::read_to_string(parent.join("dist/index.html")).unwrap(),
            "previous"
        );
        assert_eq!(names(parent), ["dist"]);
        assert_eq!(result.restored, [parent.join("dist")]);

        // A stale previous next to a published output is just removed, and
        // a recorded destination outside the shared parent is never used.
        stage_with_owner(&stage, &me, exited_pid(), &parent.join("dist"));
        std::fs::create_dir(stage.join("previous")).unwrap();
        let elsewhere = parent.join(".zfb-cloudflare-stage-elsewhere");
        stage_with_owner(
            &elsewhere,
            &me,
            exited_pid(),
            &tmp.path().join("nested/dist"),
        );
        std::fs::create_dir(elsewhere.join("previous")).unwrap();
        let result = clean_stale_stages_as(
            parent,
            ".zfb-cloudflare-stage-",
            StageScope::RecordedOwner,
            &me,
        );
        assert_eq!(names(parent), [".zfb-cloudflare-stage-elsewhere", "dist"]);
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
    }

    #[test]
    fn a_stage_that_cannot_be_restored_is_kept_with_a_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path();
        std::fs::create_dir_all(parent.join(".zfb-stage-killed/previous")).unwrap();
        let unreachable = parent.join("missing-parent/v1");
        let result = clean_stale_stages(
            parent,
            ".zfb-stage-",
            StageScope::HeldLock {
                destination: &unreachable,
            },
        );
        assert_eq!(names(parent), [".zfb-stage-killed"]);
        assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
        assert!(result.warnings[0].contains(".zfb-stage-killed"));
    }

    #[test]
    fn current_process_reads_as_alive_and_an_exited_one_as_dead() {
        assert_eq!(process_state(std::process::id()), ProcessState::Alive);
        assert_eq!(process_state(exited_pid()), ProcessState::Dead);
    }
}
