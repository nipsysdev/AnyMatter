//! Sleeping stand-in for an engine-spawned helper. Compiled rather
//! than copied from the system: platform binaries like /bin/sleep are
//! killed at exec from unsigned contexts, which would fake the test's
//! group-kill assertion.

use std::thread;
use std::time::Duration;

fn main() {
    thread::sleep(Duration::from_secs(300));
}
