//! Local PTY lifetime demonstration; see rust/relay/README.md.
#[cfg(unix)]
mod unix {
    use std::ffi::CString;
    use std::fs::File;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::time::{Duration, Instant};

    #[cfg_attr(any(target_os = "linux", target_os = "android"), link(name = "util"))]
    extern "C" {
        fn forkpty(
            master: *mut libc::c_int,
            name: *mut libc::c_char,
            termios: *const libc::termios,
            winsize: *const libc::winsize,
        ) -> libc::pid_t;
    }

    struct Session {
        master: File,
        pid: libc::pid_t,
        reaped: bool,
    }
    impl Drop for Session {
        fn drop(&mut self) {
            if !self.reaped {
                unsafe {
                    libc::kill(self.pid, libc::SIGKILL);
                    libc::waitpid(self.pid, std::ptr::null_mut(), 0);
                }
            }
        }
    }
    impl Session {
        fn start() -> io::Result<Self> {
            let exe =
                CString::new(std::env::current_exe()?.as_os_str().as_encoded_bytes()).unwrap();
            let arg = CString::new("--child").unwrap();
            let mut master = -1;
            let size = libc::winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let pid =
                unsafe { forkpty(&mut master, std::ptr::null_mut(), std::ptr::null(), &size) };
            if pid < 0 {
                return Err(io::Error::last_os_error());
            }
            if pid == 0 {
                unsafe {
                    libc::execl(
                        exe.as_ptr(),
                        exe.as_ptr(),
                        arg.as_ptr(),
                        std::ptr::null::<libc::c_char>(),
                    );
                    libc::_exit(127);
                }
            }
            Ok(Self {
                master: unsafe { File::from_raw_fd(master) },
                pid,
                reaped: false,
            })
        }
        fn viewer(&mut self) -> Viewer<'_> {
            Viewer {
                master: &mut self.master,
            }
        }
        fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
            let size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            if unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &size) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        fn wait(&mut self) -> io::Result<()> {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let mut status = 0;
                let result = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
                if result == self.pid {
                    self.reaped = true;
                    if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
                        return Ok(());
                    }
                    return Err(io::Error::other(format!("child failed: {status}")));
                }
                if result < 0 {
                    return Err(io::Error::last_os_error());
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "child did not exit",
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    struct Viewer<'a> {
        master: &'a mut File,
    }
    impl Viewer<'_> {
        fn command(&mut self, command: &str) -> io::Result<String> {
            writeln!(self.master, "{command}")?;
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut output = Vec::new();
            while output.len() < 1024 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "waiting for fixture response",
                    ));
                }
                let mut poll = libc::pollfd {
                    fd: self.master.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ready =
                    unsafe { libc::poll(&mut poll, 1, remaining.as_millis().max(1) as i32) };
                if ready < 0 {
                    return Err(io::Error::last_os_error());
                }
                if ready == 0 {
                    continue;
                }
                let mut byte = [0];
                if self.master.read(&mut byte)? == 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "PTY closed"));
                }
                output.push(byte[0]);
                if output.ends_with(b"END\r\n") {
                    return String::from_utf8(output)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
                }
            }
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "fixture output exceeded 1024 bytes",
            ))
        }
    }
    fn child() -> io::Result<()> {
        let mut value = 0;
        for line in BufReader::new(io::stdin()).lines() {
            match line?.as_str() {
                "increment" => value += 1,
                "inspect" => (),
                "exit" => return Ok(()),
                _ => return Err(io::Error::other("unknown fixture command")),
            }
            let mut size: libc::winsize = unsafe { std::mem::zeroed() };
            if unsafe { libc::ioctl(libc::STDIN_FILENO, libc::TIOCGWINSZ, &mut size) } < 0 {
                return Err(io::Error::last_os_error());
            }
            println!(
                "STATE pid={} value={} rows={} cols={}\nEND",
                std::process::id(),
                value,
                size.ws_row,
                size.ws_col
            );
            io::stdout().flush()?;
        }
        Ok(())
    }
    pub fn run() -> io::Result<()> {
        if std::env::args().nth(1).as_deref() == Some("--child") {
            return child();
        }
        let mut session = Session::start()?;
        let expected = format!("STATE pid={} value=1 rows=24 cols=80", session.pid);
        let first = session.viewer().command("increment")?;
        if !first.contains(&expected) {
            return Err(io::Error::other(format!("first viewer: {first:?}")));
        }
        println!("viewer 1: {expected}; detached");
        session.resize(40, 100)?;
        let expected = format!("STATE pid={} value=1 rows=40 cols=100", session.pid);
        let second = session.viewer().command("inspect")?;
        if !second.contains(&expected) {
            return Err(io::Error::other(format!("second viewer: {second:?}")));
        }
        println!("viewer 2: {expected}");
        writeln!(session.master, "exit")?;
        session.wait()?;
        println!("child exited cleanly");
        Ok(())
    }
}
#[cfg(unix)]
fn main() -> std::io::Result<()> {
    unix::run()
}
#[cfg(not(unix))]
fn main() {
    eprintln!("This example requires Unix");
    std::process::exit(1);
}
