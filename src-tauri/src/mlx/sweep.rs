//! Startup sweep for orphaned SwiftLM sidecars.
//!
//! A leaked model-server process (its owning app gone, so launchd is its
//! parent — ppid 1) pins gigabytes of wired GPU memory; a handful of them
//! can jetsam-storm or kernel-panic a 16 GB machine. [`sweep_orphan_sidecars`]
//! runs at every consumer startup and kills ONLY processes that are ALL of
//! (a) executing the exact sidecar binary path the caller passes,
//! (b) orphaned (ppid 1), and — when a spare port is given —
//! (c) not argv-speaking that port. The sweep's job is old-world and
//! dynamic-port debris: a healthy front-door instance whose spawner died is
//! ppid 1 with our exe path yet must survive for adoption, and the crash
//! window between a consumer's death and its watchdog belongs to the
//! watchdog's idle reaper, never to this sweep. launchd's own agents are
//! legitimately ppid-1 but never match the path; a sidecar still owned by a
//! live watchdog or an old-world consumer has a parent and is never
//! touched — path exactness is the safety, never a name match.
//!
//! Enumeration and per-pid checks go through libproc (`proc_listpids` with a
//! kernel-side ppid filter, `proc_pidinfo`, `proc_pidpath`), the supported
//! userspace ABI for this on Darwin; libc exposes no `kinfo_proc` struct for
//! Apple targets. argv reading uses raw `sysctl(KERN_PROCARGS2)` — libproc
//! offers no args accessor.

use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use libproc::bsd_info::BSDInfo;
use libproc::proc_pid::{pidinfo, pidpath};
use libproc::processes::{pids_by_type, ProcFilter};

use super::lifecycle::KILL_GRACE;

/// Kill every process executing exactly `exe_path` that has been orphaned
/// (parent pid 1 — its original owner died and launchd adopted it).
///
/// When `spare_port` is `Some`, a candidate whose argv speaks that port
/// (`--port <n>` as two tokens, or the joined `--port=<n>`) is skipped —
/// that is the shared front-door instance and must survive for adoption —
/// and a pid whose argv cannot be read is skipped too: never kill what
/// cannot be inspected. With `None`, argv is never consulted.
///
/// Each victim gets SIGTERM (its whole process group when it leads one,
/// which is the sidecar spawn contract), a grace window, then SIGKILL.
/// Returns the pids (libc `pid_t`, i.e. `i32`) confirmed dead by the end of
/// the sequence. Never signals pid 1, never signals a pid that still has a
/// live parent, never signals a process whose executable path differs from
/// `exe_path` — including by symlink: both sides are canonicalized.
// The consumer-startup call site lives outside this module.
#[allow(dead_code)]
pub fn sweep_orphan_sidecars(exe_path: &Path, spare_port: Option<u16>) -> Vec<i32> {
    let target = resolved(exe_path);
    let me = std::process::id() as i32;
    let mut killed = Vec::new();
    let Ok(pids) = pids_by_type(ProcFilter::ByParentProcess { ppid: 1 }) else {
        return killed; // unreadable process table: the sweep is best-effort
    };
    for raw in pids {
        let pid = raw as i32;
        // launchd itself (and this process) can never be a sweep target,
        // whatever the enumeration says.
        if pid <= 1 || pid == me {
            continue;
        }
        let runs_target = pidpath(pid)
            .ok()
            .is_some_and(|path| resolved(Path::new(&path)) == target);
        if !runs_target {
            continue;
        }
        if let Some(port) = spare_port {
            match proc_argv(pid) {
                // The front-door instance: spared for adoption.
                Some(argv) if argv_speaks_port(&argv, port) => continue,
                // Unreadable argv: fail safe, never signal what was not
                // inspected.
                None => continue,
                Some(_) => {}
            }
        }
        if terminate_orphan(pid) {
            killed.push(pid);
        }
    }
    killed
}

/// Canonicalized form for path comparison. Falls back to the literal path
/// when the file no longer resolves (canonicalize fails) so a running
/// process whose binary was replaced or deleted is still compared — the
/// kernel reports its vnode path, which then matches only verbatim.
fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// argv (plus trailing env) strings of `pid` via `sysctl(KERN_PROCARGS2)`:
/// the buffer is a leading argc int, the executable path, then each argv
/// string NUL-terminated, then env strings. Splitting on NULs and dropping
/// the first non-empty string (the exe path) yields the token stream; the
/// trailing env strings ride along, which can only over-spare a candidate,
/// never over-kill one. `None` means the read failed and the pid must be
/// treated as uninspectable.
fn proc_argv(pid: i32) -> Option<Vec<Vec<u8>>> {
    let argc_len = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut len = 0usize;
    // SAFETY: sizing call — with a null old buffer, sysctl only writes `len`.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    if len <= argc_len {
        return None;
    }
    let mut buf = vec![0u8; len];
    // SAFETY: sysctl writes at most the previously sized `len` bytes.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    buf.truncate(len);
    let mut tokens: Vec<Vec<u8>> = buf[argc_len..]
        .split(|&b| b == 0)
        .filter(|tok| !tok.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    if tokens.is_empty() {
        return Some(Vec::new());
    }
    tokens.remove(0); // the first string is the executable path, not argv
    Some(tokens)
}

/// True when the token stream names `port` as a `--port` value — the
/// two-token form (`--port`, decimal) or the joined `--port=<decimal>`.
fn argv_speaks_port(tokens: &[Vec<u8>], port: u16) -> bool {
    let decimal = port.to_string().into_bytes();
    let joined = format!("--port={port}").into_bytes();
    tokens
        .windows(2)
        .any(|pair| pair[0].as_slice() == b"--port" && pair[1].as_slice() == decimal.as_slice())
        || tokens.iter().any(|tok| tok.as_slice() == joined.as_slice())
}

fn ppid_of(pid: i32) -> Option<i32> {
    let info = pidinfo::<BSDInfo>(pid, 0).ok()?;
    Some(info.pbi_ppid as i32)
}

fn pid_exists(pid: i32) -> bool {
    // SAFETY: signal 0 is the documented existence probe — nothing is sent.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// SIGTERM → grace → SIGKILL for one verified orphan. The ppid is re-read
/// immediately before signaling, so a process that was re-parented or a pid
/// that got reused between enumeration and now is left alone. Returns true
/// only when the pid is gone at the end.
fn terminate_orphan(pid: i32) -> bool {
    if ppid_of(pid) != Some(1) {
        return false;
    }
    if !signal_orphan_group(pid, libc::SIGTERM) {
        return false; // e.g. EPERM: not ours to signal, stop here
    }
    if gone_after(pid, KILL_GRACE, Duration::from_millis(50)) {
        return true;
    }
    signal_orphan_group(pid, libc::SIGKILL);
    gone_after(pid, Duration::from_secs(1), Duration::from_millis(25)) || !pid_exists(pid)
}

/// Signal the process group led by `pid`, falling back to the pid itself
/// when no such group exists (an orphan that never was a group leader —
/// killpg yields ESRCH). Returns false when the kernel refuses the signal
/// outright (EPERM and friends) so the caller can skip the grace wait.
fn signal_orphan_group(pid: i32, sig: libc::c_int) -> bool {
    // SAFETY: killpg/kill only deliver `sig` to the named ids; both pids are
    // plain integers, and pid 1 is excluded by the caller.
    unsafe {
        if libc::killpg(pid, sig) == 0 {
            return true;
        }
        if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            return libc::kill(pid, sig) == 0;
        }
        false
    }
}

fn gone_after(pid: i32, window: Duration, poll: Duration) -> bool {
    let deadline = Instant::now() + window;
    while Instant::now() < deadline {
        if !pid_exists(pid) {
            return true;
        }
        thread::sleep(poll);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    /// Sleeps long enough for every assertion, ignores any argv, and dies
    /// on SIGTERM/SIGKILL via the default dispositions (no handlers).
    const STANDIN_SRC: &str = r#"fn main() {
        std::thread::sleep(std::time::Duration::from_secs(300));
    }"#;

    /// Temp dir removed on drop, holding a freshly compiled stand-in sidecar
    /// binary. A copied `/bin/sleep` cannot stand in: Apple platform
    /// binaries are SIGKILLed by the kernel at exec when run from outside
    /// the sealed system volume. Compiling also gives every test a
    /// path-unique binary, so parallel tests sweeping at different paths can
    /// never collide.
    struct FakeSidecar {
        #[allow(dead_code)] // kept alive for the Drop path; read via bin
        dir: PathBuf,
        bin: PathBuf,
    }

    impl FakeSidecar {
        fn new(tag: &str) -> Self {
            let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("anymatter-sweep-{}-{tag}-{n}", std::process::id()));
            fs::create_dir_all(&dir).expect("create temp dir");
            let bin = compile_stand_in(&dir, "fake-swiftlm");
            Self { dir, bin }
        }
    }

    /// Compile the stand-in source into `dir/name` and return its path.
    fn compile_stand_in(dir: &Path, name: &str) -> PathBuf {
        let src = dir.join("stand_in.rs");
        let bin = dir.join(name);
        fs::write(&src, STANDIN_SRC).expect("write stand-in source");
        let out = Command::new("rustc")
            .arg("--edition=2021")
            .arg("-o")
            .arg(&bin)
            .arg(&src)
            .output()
            .expect("run rustc for the stand-in");
        assert!(
            out.status.success(),
            "rustc stand-in failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        bin
    }

    impl Drop for FakeSidecar {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// SIGKILL on drop for planted orphans (not our children — wait() is
    /// impossible, launchd reaps them; kill-and-forget is all there is).
    struct KillOnDrop(i32);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            // SAFETY: signal delivery only; ESRCH just means already gone.
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
    }

    /// kill + reap on drop for processes we spawned ourselves.
    struct ChildGuard(Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn wait_until(what: &str, ok: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if ok() {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        panic!("{what} did not happen within 10s");
    }

    /// Spawn `bin` with `args` via a short-lived zsh that backgrounds it and
    /// exits, so the stand-in ends up reparented to launchd (ppid 1) — a
    /// real orphan carrying the given argv. Its stdout/stderr go to
    /// /dev/null so the pipe back to us closes at zsh exit, not when the
    /// orphan eventually dies. Waits until the orphan is observably
    /// executing `bin`: reparenting can complete while the child is still
    /// between fork and exec, and in that window the process still shows
    /// zsh as its executable.
    fn plant_orphan(bin: &Path, args: &[&str]) -> i32 {
        let mut cmd = Command::new("/bin/zsh");
        cmd.arg("-c")
            .arg(r#""$@" >/dev/null 2>&1 & echo $!"#)
            .arg("plant-orphan") // $0; $@ = bin + args
            .arg(bin);
        cmd.args(args);
        let out = cmd.output().expect("run zsh orphan planter");
        assert!(out.status.success(), "zsh planter failed");
        let pid: i32 = String::from_utf8(out.stdout)
            .expect("utf8 planter output")
            .trim()
            .parse()
            .expect("planter printed a pid");
        assert!(pid > 1);
        let running_bin = resolved(bin);
        wait_until("orphan reparented to launchd", || ppid_of(pid) == Some(1));
        wait_until("orphan executing the stand-in", || {
            pidpath(pid).is_ok_and(|p| resolved(Path::new(&p)) == running_bin)
        });
        pid
    }

    #[test]
    fn sweep_kills_orphan_running_exact_binary() {
        let fake = FakeSidecar::new("kill-exact");
        let pid = plant_orphan(&fake.bin, &[]);
        let _guard = KillOnDrop(pid);

        let killed = sweep_orphan_sidecars(&fake.bin, None);

        assert!(
            killed.contains(&pid),
            "orphan {pid} must be swept, got {killed:?}"
        );
        assert!(!pid_exists(pid), "orphan must be gone after the sweep");
    }

    #[test]
    fn sweep_spares_normally_parented_process_of_same_binary() {
        let fake = FakeSidecar::new("spare-parented");
        let child = Command::new(&fake.bin)
            .arg("300")
            .spawn()
            .expect("spawn parented stand-in");
        let pid = child.id() as i32;
        let _guard = ChildGuard(child);

        let killed = sweep_orphan_sidecars(&fake.bin, None);

        assert!(
            !killed.contains(&pid),
            "a process with a live parent must survive, got {killed:?}"
        );
        assert!(pid_exists(pid), "parented process must still be alive");
    }

    #[test]
    fn sweep_spares_orphan_of_different_binary() {
        let fake = FakeSidecar::new("target-path");
        let other_bin = compile_stand_in(&fake.dir, "fake-other-server");
        let other_pid = plant_orphan(&other_bin, &[]);
        let _guard = KillOnDrop(other_pid);

        let killed = sweep_orphan_sidecars(&fake.bin, None);

        assert!(
            !killed.contains(&other_pid),
            "an orphan of a different binary must survive, got {killed:?}"
        );
        assert!(
            pid_exists(other_pid),
            "other-binary orphan must still be alive"
        );
    }

    #[test]
    fn sweep_with_unmatched_path_returns_empty_and_harms_nothing() {
        let fake = FakeSidecar::new("no-target");
        let bystander = plant_orphan(&fake.bin, &[]);
        let _guard = KillOnDrop(bystander);

        let ghost = fake.dir.join("never-spawned");
        let killed = sweep_orphan_sidecars(&ghost, None);

        assert!(killed.is_empty(), "nothing matches, got {killed:?}");
        assert!(
            pid_exists(bystander),
            "an unmatched sweep must not touch anything"
        );
    }

    #[test]
    fn sweep_spares_orphan_speaking_the_spare_port() {
        let fake = FakeSidecar::new("spare-door");
        let pid = plant_orphan(&fake.bin, &["--host", "127.0.0.1", "--port", "47610"]);
        let _guard = KillOnDrop(pid);

        let killed = sweep_orphan_sidecars(&fake.bin, Some(47610));

        assert!(
            !killed.contains(&pid),
            "the front-door instance must be spared for adoption, got {killed:?}"
        );
        assert!(
            pid_exists(pid),
            "the front-door instance must survive the sweep"
        );
    }

    #[test]
    fn sweep_spares_orphan_using_the_joined_port_form() {
        let fake = FakeSidecar::new("spare-joined");
        let pid = plant_orphan(&fake.bin, &["--port=47610"]);
        let _guard = KillOnDrop(pid);

        let killed = sweep_orphan_sidecars(&fake.bin, Some(47610));

        assert!(
            !killed.contains(&pid),
            "the joined --port=<n> form must spare too, got {killed:?}"
        );
        assert!(pid_exists(pid), "the joined-form orphan must survive");
    }

    #[test]
    fn sweep_kills_port_speaker_when_spare_port_mismatches_or_is_absent() {
        let fake = FakeSidecar::new("spare-mismatch");

        let mismatch = plant_orphan(&fake.bin, &["--port", "47610"]);
        let _guard = KillOnDrop(mismatch);
        let killed = sweep_orphan_sidecars(&fake.bin, Some(47611));
        assert!(
            killed.contains(&mismatch),
            "a port other than the spare must not spare, got {killed:?}"
        );

        let unset = plant_orphan(&fake.bin, &["--port", "47610"]);
        let _guard = KillOnDrop(unset);
        let killed = sweep_orphan_sidecars(&fake.bin, None);
        assert!(
            killed.contains(&unset),
            "no spare port means no sparing, got {killed:?}"
        );
    }
}
