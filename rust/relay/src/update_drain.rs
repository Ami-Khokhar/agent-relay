//! In-memory update drain. Caller holds the admission lock and authenticates the owner.
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs::File, io::Read};

#[derive(Default)]
pub(crate) struct Drain {
    hold: Option<Hold>,
}
struct Hold {
    transaction: String,
    revision: String,
    capability: String,
    request: Option<String>,
}

fn id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.~-".contains(&b))
}
fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn equal(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}
fn error(code: &str, message: &str) -> Value {
    json!({"error":code,"message":message})
}
fn token() -> Result<String, ()> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| ())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
impl Drain {
    pub(crate) fn is_held(&self) -> bool {
        self.hold.is_some()
    }
    pub(crate) fn route(
        &mut self,
        method: &str,
        query: &BTreeMap<String, String>,
        body: &Value,
        revision: Option<&str>,
        active: usize,
        queued: usize,
        workflows: usize,
    ) -> (u16, Value) {
        let params = if method == "GET" {
            serde_json::to_value(query).unwrap()
        } else {
            body.clone()
        };
        let transaction = params["transactionId"].as_str().unwrap_or("");
        if !id(transaction) {
            return (
                400,
                error(
                    "invalid_transaction_id",
                    "transactionId must match [A-Za-z0-9_.~-] and be at most 128 characters",
                ),
            );
        }
        let rev = params["revision"].as_str().unwrap_or("");
        if !hex(rev, 40) {
            return (
                400,
                error("invalid_revision", "revision must be a 40-hex commit"),
            );
        }
        let cap = params["capability"].as_str().unwrap_or("");
        if method != "POST" && !hex(cap, 64) {
            return (
                400,
                error(
                    "invalid_capability",
                    "capability must be a 64-hex token the relay issued",
                ),
            );
        }
        if method == "POST" {
            let request = params.get("requestId").filter(|v| !v.is_null());
            if request.is_some_and(|v| !v.as_str().is_some_and(id)) {
                return (
                    400,
                    error(
                        "invalid_request_id",
                        "requestId must match [A-Za-z0-9_.~-] and be at most 128 characters",
                    ),
                );
            }
            let request = request.and_then(Value::as_str);
            if let Some(hold) = &self.hold {
                if hold.transaction != transaction {
                    return (
                        409,
                        json!({"error":"drain_held","message":format!("A drain is already held by transaction {}",hold.transaction),"heldBy":hold.transaction}),
                    );
                }
                if hold.revision != rev {
                    return (
                        409,
                        error(
                            "revision_mismatch",
                            &format!("the drain was acquired for revision {}", hold.revision),
                        ),
                    );
                }
                let recovered = request
                    .zip(hold.request.as_deref())
                    .is_some_and(|(a, b)| equal(a, b));
                let mut view = Self::view(hold, active, queued, workflows);
                view["reacquired"] = json!(true);
                view["recovered"] = json!(recovered);
                if recovered {
                    view["capability"] = json!(hold.capability);
                }
                return (200, view);
            }
            if revision != Some(rev) {
                return (
                    409,
                    error(
                        "revision_mismatch",
                        &format!(
                            "the relay runs revision {}, not {}",
                            revision.unwrap_or("unknown"),
                            rev
                        ),
                    ),
                );
            }
            let capability = match token() {
                Ok(v) => v,
                Err(()) => {
                    return (
                        500,
                        error("random_unavailable", "could not create drain capability"),
                    )
                }
            };
            let hold = Hold {
                transaction: transaction.into(),
                revision: rev.into(),
                capability,
                request: request.map(str::to_owned),
            };
            let mut view = Self::view(&hold, active, queued, workflows);
            view["capability"] = json!(hold.capability);
            view["reacquired"] = json!(false);
            view["recovered"] = json!(false);
            self.hold = Some(hold);
            return (200, view);
        }
        if method != "GET" && method != "DELETE" {
            return (405, error("method_not_allowed", "unsupported drain method"));
        }
        let Some(hold) = &self.hold else {
            return if method == "GET" {
                (409,error("drain_not_held","No drain is held; nothing this capability may still own is holding admission closed"))
            } else {
                (409, json!({"error":"drain_not_held"}))
            };
        };
        if !equal(cap, &hold.capability) {
            return (403, json!({"error":"capability_mismatch"}));
        }
        if transaction != hold.transaction {
            return (
                409,
                error(
                    "transaction_mismatch",
                    &format!("the drain is held by transaction {}", hold.transaction),
                ),
            );
        }
        if rev != hold.revision {
            return (
                409,
                error(
                    "revision_mismatch",
                    &format!("the drain was acquired for revision {}", hold.revision),
                ),
            );
        }
        if method == "GET" {
            return (200, Self::view(hold, active, queued, workflows));
        }
        self.hold = None;
        (
            200,
            json!({"released":true,"transactionId":transaction,"active":active,"queued":queued,"workflows":workflows}),
        )
    }
    fn view(h: &Hold, active: usize, queued: usize, workflows: usize) -> Value {
        json!({"transactionId":h.transaction,"revision":h.revision,"held":true,"quiesced":active == 0 && queued == 0 && workflows == 0,"active":active,"queued":queued,"workflows":workflows})
    }
}

/// Read-only idle view for `GET /v1/admin/update/idle`. Computing it never
/// acquires a hold, so admission stays open while an updater polls it.
/// `durable_queued` counts durable intake entries (lane D); they are not
/// running work and do not by themselves block activation.
pub(crate) fn idle_view(
    revision: Option<&str>,
    active: usize,
    queued: usize,
    workflows: usize,
    durable_queued: usize,
    held: bool,
) -> Value {
    json!({"idle": active == 0 && queued == 0 && workflows == 0, "revision": {"commit": revision}, "active": active, "queued": queued, "workflows": workflows, "durableQueued": durable_queued, "held": held})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn acquisition_replay_and_capability_bound_release() {
        let mut d = Drain::default();
        let rev = "a".repeat(40);
        let q = BTreeMap::new();
        let request = json!({"transactionId":"tx","revision":rev,"requestId":"attempt"});
        let (status, first) = d.route("POST", &q, &request, Some(&rev), 1, 0, 0);
        assert_eq!(status, 200);
        assert_eq!(first["quiesced"], false);
        assert!(d.is_held());
        let (_, retry) = d.route("POST", &q, &request, Some(&rev), 0, 0, 0);
        assert_eq!(retry["capability"], first["capability"]);
        assert_eq!(retry["recovered"], true);
        let mut other = request.clone();
        other["requestId"] = json!("other");
        let (_, later) = d.route("POST", &q, &other, Some(&rev), 0, 0, 0);
        assert!(later.get("capability").is_none());
        assert_eq!(later["recovered"], false);
        let wrong = json!({"transactionId":"tx","revision":rev,"capability":"b".repeat(64)});
        assert_eq!(d.route("DELETE", &q, &wrong, Some(&rev), 0, 0, 0).0, 403);
        assert!(d.is_held());
        let params = json!({"transactionId":"tx","revision":rev,"capability":first["capability"]});
        let query = params
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
            .collect();
        assert_eq!(
            d.route("GET", &query, &Value::Null, Some(&rev), 0, 0, 0).1["quiesced"],
            true
        );
        assert_eq!(d.route("DELETE", &q, &params, Some(&rev), 0, 0, 0).0, 200);
        assert!(!d.is_held());
        assert_eq!(
            d.route("GET", &query, &Value::Null, Some(&rev), 0, 0, 0).1["error"],
            "drain_not_held"
        );
    }
    #[test]
    fn idle_view_reports_counts_without_holding() {
        let rev = "a".repeat(40);
        let idle = idle_view(Some(&rev), 0, 0, 0, 3, false);
        assert_eq!(idle["idle"], true);
        assert_eq!(idle["durableQueued"], 3);
        assert_eq!(idle["held"], false);
        assert_eq!(idle["revision"]["commit"], rev.as_str());
        for (a, q, w) in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
            assert_eq!(idle_view(Some(&rev), a, q, w, 0, false)["idle"], false);
        }
        assert_eq!(idle_view(Some(&rev), 0, 0, 0, 9, true)["held"], true);
        assert_eq!(idle_view(None, 0, 0, 0, 0, false)["revision"]["commit"], Value::Null);
    }
    #[test]
    fn invalid_and_foreign_requests_never_release_hold() {
        let mut d = Drain::default();
        let q = BTreeMap::new();
        let rev = "a".repeat(40);
        assert_eq!(d.route("POST", &q, &json!({}), Some(&rev), 0, 0, 0).0, 400);
        assert_eq!(
            d.route(
                "POST",
                &q,
                &json!({"transactionId":"tx","revision":rev}),
                None,
                0,
                0,
                0
            )
            .0,
            409
        );
        let (_, first) = d.route(
            "POST",
            &q,
            &json!({"transactionId":"tx","revision":rev}),
            Some(&rev),
            0,
            0,
            0,
        );
        assert_eq!(
            d.route(
                "POST",
                &q,
                &json!({"transactionId":"other","revision":rev}),
                Some(&rev),
                0,
                0,
                0
            )
            .1["error"],
            "drain_held"
        );
        assert_eq!(
            d.route(
                "DELETE",
                &q,
                &json!({"transactionId":"other","revision":rev,"capability":first["capability"]}),
                Some(&rev),
                0,
                0,
                0
            )
            .1["error"],
            "transaction_mismatch"
        );
        assert!(d.is_held());
    }
}
