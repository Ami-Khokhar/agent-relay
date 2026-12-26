//! Publisher-side fixture generator (test keys only, never production).
//! Usage: cargo run --manifest-path rust/relay/Cargo.toml --example release_metadata_fixture -- <payload.json> <seed-hex-64> [keyId]
//! Prints the signed envelope JSON, then a line `---TRUST---`, then trust JSON.
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
fn canonical(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Number(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Value::String(s) => out.extend_from_slice(serde_json::to_string(s).unwrap().as_bytes()),
        Value::Array(a) => { out.push(b'['); a.iter().enumerate().for_each(|(i,x)| { if i>0 {out.push(b',');} canonical(x,out); }); out.push(b']'); }
        Value::Object(m) => { let mut ks: Vec<_> = m.keys().collect(); ks.sort(); out.push(b'{'); ks.iter().enumerate().for_each(|(i,k)| { if i>0 {out.push(b',');} out.extend_from_slice(serde_json::to_string(k).unwrap().as_bytes()); out.push(b':'); canonical(&m[*k], out); }); out.push(b'}'); }
    }
}
fn main() {
    let args: Vec<String> = std::env::args().collect();
    assert!(args.len() >= 3, "usage: <payload.json> <seed-hex-64> [keyId]");
    let key_id = args.get(3).map(String::as_str).unwrap_or("release-fixture-1");
    let payload: Value = serde_json::from_str(&std::fs::read_to_string(&args[1]).unwrap()).unwrap();
    let seed_hex = &args[2];
    assert_eq!(seed_hex.len(), 64);
    let seed: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&seed_hex[2*i..2*i+2], 16).unwrap()).collect();
    let key = SigningKey::from_bytes(seed.as_slice().try_into().unwrap());
    let mut bytes = Vec::new(); canonical(&payload, &mut bytes);
    let sig: String = key.sign(&bytes).to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    let pub_hex: String = key.verifying_key().to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    println!("{}", json!({"schema":"agent-relay.release-metadata/v1","payload":payload,
        "signatures":[{"keyId":key_id,"algorithm":"ed25519","signature":sig}]}));
    println!("---TRUST---");
    println!("{}", json!({"schema":"agent-relay.release-trust/v1",
        "keys":[{"keyId":key_id,"algorithm":"ed25519","publicKey":pub_hex}]}));
}
