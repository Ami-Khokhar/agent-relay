use std::{fmt::Arguments, io::Write};

pub(crate) fn write(message: Arguments) {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
    let _ = writeln!(std::io::stderr(), "{now} relay: {message}");
}

macro_rules! log {
    ($($message:tt)*) => {
        crate::log::write(format_args!($($message)*))
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_line_of_the_log_says_when() {
        for (name, code) in crate::stores::tests::production_source() {
            assert!(!code.contains("eprintln!(\"relay: "), "{name} writes to the log without the time: use log!");
        }
    }
}
