use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::exit;
use std::thread::sleep;
use std::time::{Duration, Instant};

use libc::{c_int, c_short, pid_t};

const USAGE: &str = "usage: sidecar-watchdog --pgid <N> [--claims <PATH>] [--idle-secs <S>] \
                     [--poll-secs <S>] [--grace-secs <S>] (seconds flags accept 0 < S <= 86400)";

struct Args {
    pgid: pid_t,
    claims: Option<PathBuf>,
    idle_secs: f64,
    poll_secs: f64,
    grace_secs: f64,
}

fn die_usage() -> ! {
    eprintln!("{USAGE}");
    exit(2);
}

fn flag_value(argv: &[String], i: &mut usize) -> String {
    *i += 1;
    match argv.get(*i) {
        Some(v) => v.clone(),
        None => die_usage(),
    }
}

fn secs(value: &str) -> f64 {
    match value.parse::<f64>() {
        // Upper-bounded so the Duration conversion can never overflow.
        Ok(s) if s.is_finite() && s > 0.0 && s <= 86_400.0 => s,
        _ => die_usage(),
    }
}

fn parse_args() -> Args {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut pgid = None;
    let mut claims = None;
    let mut idle_secs = 300.0;
    let mut poll_secs = 15.0;
    let mut grace_secs = 2.0;

    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--pgid" => match flag_value(&argv, &mut i).parse::<i64>() {
                Ok(n) if (1..=pid_t::MAX as i64).contains(&n) => pgid = Some(n as pid_t),
                _ => die_usage(),
            },
            "--claims" => claims = Some(PathBuf::from(flag_value(&argv, &mut i))),
            "--idle-secs" => idle_secs = secs(&flag_value(&argv, &mut i)),
            "--poll-secs" => poll_secs = secs(&flag_value(&argv, &mut i)),
            "--grace-secs" => grace_secs = secs(&flag_value(&argv, &mut i)),
            _ => die_usage(),
        }
        i += 1;
    }

    Args {
        pgid: pgid.unwrap_or_else(|| die_usage()),
        claims,
        idle_secs,
        poll_secs,
        grace_secs,
    }
}

fn main() {
    let args = parse_args();
    // Refusing our own group: killpg on it would take the watchdog down with the server.
    if args.pgid == unsafe { libc::getpgrp() } {
        die_usage();
    }
    supervise(&args);
    reclaim(&args);
}

fn group_alive(pgid: pid_t) -> bool {
    if unsafe { libc::killpg(pgid, 0) } == 0 {
        return true;
    }
    // Only ESRCH counts as gone; races (e.g. EPERM) read as alive.
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

fn supervise(args: &Args) {
    let timeout_ms = (args.poll_secs * 1000.0).min(i32::MAX as f64) as c_int;
    loop {
        let mut pfd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN as c_short,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if ready == -1 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return;
        }
        if ready == 0 {
            if !group_alive(args.pgid) {
                exit(0);
            }
            continue;
        }
        let revents = pfd.revents as c_int;
        if revents & (libc::POLLERR as c_int | libc::POLLNVAL as c_int) != 0 {
            return;
        }
        if revents & (libc::POLLIN as c_int | libc::POLLHUP as c_int) != 0 {
            let mut byte = [0u8; 1];
            let n = unsafe { libc::read(0, byte.as_mut_ptr().cast(), 1) };
            if n == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if n <= 0 || byte[0] == b'R' {
                return;
            }
        }
    }
}

enum Claims {
    Free,
    Held,
    Unverifiable,
}

fn probe_claims(path: &Path) -> Claims {
    // Never unlink the claims file: a re-created inode would hand later
    // openers independent flocks and defeat liveness detection. A
    // missing parent dir means every probe reads Unverifiable and the
    // sidecar is never reaped — self-heal by creating it.
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(file) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
    else {
        return Claims::Unverifiable;
    };
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Claims::Free
    } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK) {
        Claims::Held
    } else {
        Claims::Unverifiable
    }
}

fn reclaim(args: &Args) {
    let Some(claims_path) = &args.claims else {
        kill_group(args.pgid, args.grace_secs);
    };
    let poll = Duration::from_secs_f64(args.poll_secs);
    let idle_target = Duration::from_secs_f64(args.idle_secs);
    let mut idle = Duration::ZERO;
    loop {
        sleep(poll);
        if !group_alive(args.pgid) {
            exit(0);
        }
        match probe_claims(claims_path) {
            Claims::Free => {
                idle += poll;
                if idle >= idle_target {
                    kill_group(args.pgid, args.grace_secs);
                }
            }
            Claims::Held | Claims::Unverifiable => idle = Duration::ZERO,
        }
    }
}

fn kill_group(pgid: pid_t, grace_secs: f64) -> ! {
    eprintln!("sidecar-watchdog: killing pgid {pgid}");
    unsafe { libc::killpg(pgid, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs_f64(grace_secs);
    while Instant::now() < deadline {
        if !group_alive(pgid) {
            exit(0);
        }
        sleep(Duration::from_millis(50));
    }
    unsafe { libc::killpg(pgid, libc::SIGKILL) };
    exit(0);
}
