//! SwiftLM child-process lifecycle: spawn, pidfile adoption, process-group kill.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::health::probe_healthy;
use super::MlxServer;

pub(super) const KILL_GRACE: Duration = Duration::from_secs(2);

pub(crate) fn spawn_server(
    sidecar: &Path,
    model: &str,
    port: u16,
    pidfile: &Path,
    state: &MlxServer,
) -> io::Result<()> {
    let log_path = pidfile.with_file_name("mlx-server.log");
    let (out, err) = match File::create(&log_path) {
        Ok(f) => {
            let e = f
                .try_clone()
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::null());
            (Stdio::from(f), e)
        }
        Err(_) => (Stdio::null(), Stdio::null()),
    };

    let mut cmd = Command::new(sidecar);
    cmd.arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .arg("--model")
        .arg(model)
        // The sidecar must not share the parent's stdin — the CLI's
        // MCP transport owns that pipe.
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    // SwiftLM requires `mlx.metallib` next to the binary (same dir); MLX aborts
    // at first model load if it can't find it. The metallib is bundled in the
    // same resource dir as the sidecar, so run with CWD set there.
    if let Some(dir) = sidecar.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let child = cmd.spawn()?;
    let pid = child.id();
    if let Ok(mut f) = File::create(pidfile) {
        // Pidfile format: exactly 3 lines — pid, port, model.
        let _ = writeln!(f, "{pid}\n{port}\n{model}");
    }
    state.set_child(child);
    Ok(())
}

// ---- helpers ----

pub(crate) fn try_adopt(pidfile: &Path) -> Option<(i32, String, String)> {
    let text = fs::read_to_string(pidfile).ok()?;
    let mut lines = text.lines();
    let pid: i32 = lines.next()?.trim().parse().ok()?;
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let model = lines.next()?.trim().to_string();
    // A 4-line pidfile does not match the three-line format: remove it
    // and spawn fresh rather than adopting it.
    if lines.next().is_some() {
        let _ = fs::remove_file(pidfile);
        return None;
    }

    // Reject sentinels (0 / -1) which make kill(2) lie, and dead PIDs.
    if pid <= 0 || !pid_alive(pid) {
        let _ = fs::remove_file(pidfile);
        return None;
    }
    // Confirm the port is genuinely our SwiftLM sidecar before trusting.
    let base = format!("http://127.0.0.1:{port}");
    if !probe_healthy(&base, &model) {
        // Alive but not our healthy server: a hung/stale orphan still holding
        // its GPU memory and port. Kill its group so the fresh spawn we are
        // about to do doesn't leak it forever. (Residual pid-reuse risk on a
        // stale pidfile is accepted: same user, same machine.)
        kill_group(pid);
        let _ = fs::remove_file(pidfile);
        return None;
    }
    Some((pid, base, model))
}

/// Kill an entire process group (pgid == pid, the spawn contract): SIGTERM,
/// grace window, then SIGKILL. `killpg(pid, 0)` is the existence probe
/// (signal 0 = no delivery) — ESRCH means every member is gone. Reaping is
/// the caller's concern: a spawned child goes through `Child::wait`; an
/// adopted pid is not our child (its original parent died — it was reparented
/// to launchd, which reaps it).
#[cfg(unix)]
pub(crate) fn kill_group(pid: i32) {
    let gone = || unsafe { libc::killpg(pid, 0) != 0 };
    unsafe {
        libc::killpg(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + KILL_GRACE;
    while Instant::now() < deadline && !gone() {
        thread::sleep(Duration::from_millis(50));
    }
    if !gone() {
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
        let deadline = Instant::now() + KILL_GRACE;
        while Instant::now() < deadline && !gone() {
            thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_group(_pid: i32) {}

fn pid_alive(pid: i32) -> bool {
    // signal 0 = existence check, no delivery.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mlx::tests::{spawn_fake_server, temp_pidfile, HEALTH_OK_TEST_MODEL, TEST_MODEL};

    // ---- pidfile adoption ----

    #[test]
    fn try_adopt_valid_pidfile_adopts_fake_server() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let pidfile = temp_pidfile();
        fs::write(
            &pidfile,
            format!("{}\n{port}\n{TEST_MODEL}\n", std::process::id()),
        )
        .unwrap();
        let adopted = try_adopt(&pidfile);
        let _ = fs::remove_file(&pidfile); // success path keeps the file
        let (pid, base, model) = adopted.expect("live pid + healthy matching server adopts");
        assert_eq!(pid as u32, std::process::id());
        assert_eq!(base, format!("http://127.0.0.1:{port}"));
        assert_eq!(model, TEST_MODEL);
    }

    #[test]
    fn try_adopt_legacy_four_line_pidfile_is_rejected_and_deleted() {
        let pidfile = temp_pidfile();
        fs::write(
            &pidfile,
            format!(
                "{}\n1\n{TEST_MODEL}\nlegacy-extra-line\n",
                std::process::id()
            ),
        )
        .unwrap();
        assert!(
            try_adopt(&pidfile).is_none(),
            "legacy 4-line pidfile must not adopt"
        );
        assert!(!pidfile.exists(), "legacy pidfile must be deleted");
    }

    #[test]
    fn try_adopt_garbage_pidfile_returns_none() {
        let pidfile = temp_pidfile();
        fs::write(&pidfile, "not-a-pid\n9999\nsome-model\n").unwrap();
        let adopted = try_adopt(&pidfile);
        let _ = fs::remove_file(&pidfile); // parse failure keeps the file
        assert!(adopted.is_none());

        let pidfile = temp_pidfile();
        fs::write(&pidfile, "42\nnot-a-port\nsome-model\n").unwrap();
        let adopted = try_adopt(&pidfile);
        let _ = fs::remove_file(&pidfile);
        assert!(adopted.is_none());
    }

    #[test]
    fn try_adopt_dead_pid_returns_none() {
        let port = spawn_fake_server(HEALTH_OK_TEST_MODEL);
        let mut child = Command::new("/bin/sleep")
            .arg("0.01")
            .spawn()
            .expect("spawn /bin/sleep");
        let dead_pid = child.id();
        let _ = child.wait(); // reap so the pid is genuinely gone
        let pidfile = temp_pidfile();
        fs::write(&pidfile, format!("{dead_pid}\n{port}\n{TEST_MODEL}\n")).unwrap();
        // None even though a perfectly healthy server answers on the port:
        // the dead-pid check rejects before the probe.
        assert!(try_adopt(&pidfile).is_none(), "dead pid must not adopt");
        assert!(!pidfile.exists(), "dead-pid pidfile must be deleted");
    }

    #[test]
    fn try_adopt_kills_alive_but_unhealthy_orphan() {
        // A live process on the pidfile pid but nothing healthy on the port:
        // the stale orphan must be killed, not leaked alongside a fresh spawn.
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30").process_group(0);
        let mut child = cmd.spawn().expect("spawn orphan /bin/sleep");
        // A port with nothing listening: bind :0, note the port, close it.
        let closed_port = {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let p = l.local_addr().unwrap().port();
            drop(l);
            p
        };
        let pidfile = temp_pidfile();
        fs::write(
            &pidfile,
            format!("{}\n{closed_port}\n{TEST_MODEL}\n", child.id()),
        )
        .unwrap();
        assert!(
            try_adopt(&pidfile).is_none(),
            "unhealthy orphan must not adopt"
        );
        assert!(!pidfile.exists(), "orphan pidfile must be deleted");
        let status = child.wait().expect("reap killed orphan");
        assert!(
            !status.success(),
            "orphan must have been signaled by try_adopt"
        );
    }
}
