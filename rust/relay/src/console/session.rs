//! Short-lived, one-use console access held only in process memory.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use std::time::{Duration, Instant};

pub(crate) struct Session {
    bootstrap: Option<String>,
    deadline: Instant,
    attempts: u8,
    session: Option<(String, String, Instant)>,
}
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |x, (a, b)| x | (a ^ b)) == 0
}
fn secret<const N: usize>() -> Result<String, String> {
    Ok(URL_SAFE_NO_PAD.encode(crate::doorway::lifecycle::random::<N>()?))
}
impl Session {
    pub(crate) fn new() -> Result<Self, String> {
        Ok(Self {
            bootstrap: Some(secret::<24>()?),
            deadline: Instant::now() + Duration::from_secs(300),
            attempts: 0,
            session: None,
        })
    }
    pub(crate) fn bootstrap(&self) -> &str {
        self.bootstrap.as_deref().unwrap_or("")
    }
    pub(crate) fn exchange(&mut self, code: &str) -> Option<(String, String)> {
        self.attempts = self.attempts.saturating_add(1);
        if self.attempts > 10
            || Instant::now() >= self.deadline
            || !self.bootstrap.as_deref().is_some_and(|s| same(s, code))
        {
            return None;
        }
        let cookie = secret::<32>().ok()?;
        let csrf = secret::<32>().ok()?;
        self.bootstrap = None;
        self.session = Some((
            cookie.clone(),
            csrf.clone(),
            Instant::now() + Duration::from_secs(900),
        ));
        Some((cookie, csrf))
    }
    pub(crate) fn valid(&self, cookie: &str, csrf: Option<&str>) -> Option<&str> {
        let (expected, token, until) = self.session.as_ref()?;
        if Instant::now() >= *until
            || !same(cookie, expected)
            || csrf.is_some_and(|s| !same(s, token))
        {
            return None;
        }
        Some(token)
    }
    pub(crate) fn logout(&mut self) {
        self.session = None;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bootstrap_single_use_session_and_csrf() {
        let mut s = Session::new().unwrap();
        let code = s.bootstrap().to_owned();
        assert!(s.exchange("wrong").is_none());
        let (cookie, csrf) = s.exchange(&code).unwrap();
        assert!(s.exchange(&code).is_none());
        assert_eq!(s.valid(&cookie, Some(&csrf)), Some(csrf.as_str()));
        assert!(s.valid(&cookie, Some("wrong")).is_none());
        s.logout();
        assert!(s.valid(&cookie, None).is_none());
    }
    #[test]
    fn expiry_and_attempt_limit_fail_closed() {
        let mut s = Session::new().unwrap();
        let code = s.bootstrap().to_owned();
        for _ in 0..10 {
            assert!(s.exchange("wrong").is_none());
        }
        assert!(s.exchange(&code).is_none());
        let mut s = Session::new().unwrap();
        let code = s.bootstrap().to_owned();
        s.deadline = Instant::now();
        assert!(s.exchange(&code).is_none());
    }
}
