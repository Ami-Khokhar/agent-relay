use std::{fs, path::Path, process::Child, thread::sleep, time::{Duration, Instant}};

pub fn end(relay: &mut Child, folder: &Path) {
    if let Ok(None) = relay.try_wait() {
        unsafe { libc::kill(relay.id() as libc::pid_t, libc::SIGTERM) };
    }
    let _ = relay.wait();
    let limit = Instant::now() + Duration::from_secs(5);
    while fs::remove_dir_all(folder).is_err() && folder.exists() && Instant::now() < limit {
        sleep(Duration::from_millis(10));
    }
}
