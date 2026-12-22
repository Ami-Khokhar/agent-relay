//! Authenticated proof that a restarted relay serves the exact release and still
//! holds the update admission barrier for the activating transaction.
use serde_json::Value;
use std::time::{Duration, Instant};

const REVISION: &str = "/v1/agents";
const UPDATE_STATE: &str = "/v1/admin/update/state";
const POLL: Duration = Duration::from_millis(200);

pub(crate) fn prove(
    transaction: &str,
    expected_commit: &str,
    deadline: Duration,
) -> Result<Value, String> {
    poll_proof(
        transaction,
        expected_commit,
        deadline,
        |method, path, body, timeout| crate::client::owner_request(method, path, body, timeout),
        Instant::now,
        std::thread::sleep,
    )
}

pub(crate) fn prove_with<R: FnMut(&str, &str, Option<&Value>, Duration) -> Result<Value, crate::client::RequestError>>(transaction: &str, expected_commit: &str, deadline: Duration, request: R) -> Result<Value, String> {
    poll_proof(transaction, expected_commit, deadline, request, Instant::now, std::thread::sleep)
}

fn poll_proof<R, N, S>(
    transaction: &str,
    expected_commit: &str,
    duration: Duration,
    mut request: R,
    mut now: N,
    mut sleep: S,
) -> Result<Value, String>
where
    R: FnMut(&str, &str, Option<&Value>, Duration) -> Result<Value, crate::client::RequestError>,
    N: FnMut() -> Instant,
    S: FnMut(Duration),
{
    if !hex(expected_commit, 40) || transaction.is_empty() {
        return Err("invalid activation proof target".into());
    }
    if duration.is_zero() {
        return Err("activation proof needs a positive deadline".into());
    }
    let deadline = now() + duration;
    loop {
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            return Err(format!("the relay never reported the exact commit {expected_commit} within the activation deadline; activation remains blocked"));
        }
        match request("GET", REVISION, None, remaining) {
            Err(error) if error.transport => {
                let remaining = deadline.saturating_duration_since(now());
                if !remaining.is_zero() {
                    sleep(POLL.min(remaining));
                }
            }
            Err(_) => return Err("authenticated relay revision request failed".into()),
            Ok(body) => {
                let commit = body
                    .get("revision")
                    .and_then(|v| v.get("commit"))
                    .and_then(Value::as_str)
                    .filter(|v| hex(v, 40))
                    .ok_or_else(|| {
                        "the relay answered with unknown health and no exact revision".to_owned()
                    })?;
                if commit == expected_commit {
                    let remaining = deadline.saturating_duration_since(now());
                    if remaining.is_zero() {
                        return Err(format!("the relay never reported the exact commit {expected_commit} within the activation deadline; activation remains blocked"));
                    }
                    let state = request("GET", UPDATE_STATE, None, remaining)
                        .map_err(|_| "authenticated update barrier request failed".to_owned())?;
                    if state.get("admissionClosed") != Some(&Value::Bool(true))
                        || state
                            .get("barrier")
                            .and_then(|v| v.get("transactionId"))
                            .and_then(Value::as_str)
                            != Some(transaction)
                    {
                        return Err("the restarted relay does not name this transaction's admission barrier; refusing an unowned activation".into());
                    }
                    return Ok(body);
                }
                let remaining = deadline.saturating_duration_since(now());
                if !remaining.is_zero() {
                    sleep(POLL.min(remaining));
                }
            }
        }
    }
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{cell::Cell, collections::VecDeque};

    fn error(transport: bool) -> crate::client::RequestError {
        crate::client::RequestError {
            code: None,
            transport,
            message: "test".into(),
        }
    }
    fn run(
        mut replies: VecDeque<Result<Value, crate::client::RequestError>>,
        advances: bool,
    ) -> Result<Value, String> {
        let clock = Cell::new(Instant::now());
        poll_proof(
            "tx",
            &"a".repeat(40),
            Duration::from_secs(1),
            |_, _, _, _| replies.pop_front().expect("unexpected request"),
            || clock.get(),
            |d| {
                if advances {
                    clock.set(clock.get() + d)
                }
            },
        )
    }

    #[test]
    fn retries_transport_failure_then_proves_revision_and_owned_barrier() {
        let replies = VecDeque::from([
            Err(error(true)),
            Ok(json!({"revision":{"commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}})),
            Ok(json!({"admissionClosed":true,"barrier":{"transactionId":"tx"}})),
        ]);
        assert!(run(replies, false).is_ok());
    }

    #[test]
    fn refuses_missing_or_malformed_revision_immediately() {
        for body in [json!({}), json!({"revision":{"commit":"short"}})] {
            let err = run(VecDeque::from([Ok(body)]), false).unwrap_err();
            assert!(err.contains("unknown health"));
        }
    }

    #[test]
    fn keeps_polling_wrong_revision_until_deadline() {
        let replies = (0..5)
            .map(|_| Ok(json!({"revision":{"commit":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}})))
            .collect();
        assert!(run(replies, true).unwrap_err().contains("never reported"));
    }

    #[test]
    fn refuses_foreign_barrier() {
        let replies = VecDeque::from([
            Ok(json!({"revision":{"commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}})),
            Ok(json!({"admissionClosed":true,"barrier":{"transactionId":"other"}})),
        ]);
        assert!(run(replies, false)
            .unwrap_err()
            .contains("unowned activation"));
    }
}
