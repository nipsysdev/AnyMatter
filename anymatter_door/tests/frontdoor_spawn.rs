//! The live spawn route through the front door: a real compiled
//! stand-in executable, the real watchdog wiring, the health-confirm
//! loop, and teardown freeing the port. Complements the unit tests
//! (in-process fakes) and the spawn-FAILURE path.

use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anymatter_door::frontdoor::acquire;
use anymatter_door::runtime::FrontDoor;

fn standin_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_door-standin"))
}

fn unused_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

#[test]
fn spawn_route_arms_the_watchdog_and_confirms_health() {
    let state_dir =
        std::env::temp_dir().join(format!("anymatter-door-spawn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state_dir);
    std::fs::create_dir_all(&state_dir).unwrap();
    let port = unused_port();
    let door = FrontDoor {
        port,
        state_dir: state_dir.clone(),
    };

    let mut endpoint = acquire(&door, &standin_bin(), "standin-model", Some(&standin_bin()))
        .expect("the spawn route acquires a healthy endpoint");
    assert!(endpoint.spawned, "the stand-in was spawned, not adopted");
    assert_eq!(endpoint.model_id, "standin-model");
    assert_eq!(endpoint.base_url, format!("http://127.0.0.1:{port}"));

    // Teardown rides the real contract alone: release closes the
    // lifeline, the watchdog stand-in reclaims the sidecar's process
    // group, and the port frees — no manual kill from this test.
    let child = endpoint.child.take();
    endpoint.release();
    drop(endpoint);
    drop(child);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if TcpStream::connect(("127.0.0.1", port)).is_err() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the watchdog did not reclaim the sidecar group after the lifeline closed"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    std::fs::remove_dir_all(&state_dir).unwrap();
}
