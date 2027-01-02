use std::{net::TcpStream, process, sync::atomic::{AtomicU32, Ordering}};

static TAKEN: AtomicU32 = AtomicU32::new(0);

pub fn free_port() -> u16 {
    loop {
        let step = process::id().wrapping_mul(97).wrapping_add(TAKEN.fetch_add(1, Ordering::Relaxed));
        let port = 20000 + (step % 12000) as u16;
        if TcpStream::connect(("127.0.0.1", port)).is_err() {
            return port;
        }
    }
}
