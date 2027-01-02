//! Loopback-only owner-provisioned MCP doorway.
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const VERSIONS: [&str; 3] = ["2025-03-26", "2025-06-18", "2025-11-25"];
fn reply(stream: &mut TcpStream, code: i32, body: Option<Value>) {
    let data = body
        .map(|b| serde_json::to_vec(&b).unwrap_or_default())
        .unwrap_or_default();
    let reason = match code {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        _ => "Service Unavailable",
    };
    let content = if data.is_empty() {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    let auth = if code == 401 {
        "WWW-Authenticate: Bearer\r\n"
    } else {
        ""
    };
    let head=format!("HTTP/1.1 {code} {reason}\r\n{content}{auth}Cache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",data.len());
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(&data));
}
fn schema(name: &str, desc: &str, fields: &[&str]) -> Value {
    let properties = fields
        .iter()
        .map(|s| (s.to_string(), json!({"type":"string"})))
        .collect::<serde_json::Map<_, _>>();
    json!({"name":name,"description":desc,"inputSchema":{"type":"object","properties":properties,"additionalProperties":false,"required":fields}})
}
fn handle(
    stream: &mut TcpStream,
    root: &Path,
    authority: &str,
    inbox: bool,
) -> Result<(i32, Option<Value>), i32> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let mut raw = Vec::new();
    let mut byte = [0u8; 1];
    while !raw.ends_with(b"\r\n\r\n") {
        let remaining = deadline.checked_duration_since(Instant::now()).ok_or(400)?;
        stream.set_read_timeout(Some(remaining)).map_err(|_| 400)?;
        if raw.len() >= 16384 || stream.read_exact(&mut byte).is_err() {
            return Err(400);
        }
        raw.push(byte[0]);
    }
    let text = std::str::from_utf8(&raw).map_err(|_| 400)?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().ok_or(400)?.split(' ');
    let method = first.next().ok_or(400)?;
    let path = first.next().ok_or(400)?;
    let version = first.next().ok_or(400)?;
    if first.next().is_some() || !["HTTP/1.0", "HTTP/1.1"].contains(&version) {
        return Err(400);
    }
    let runner = inbox && path == "/runner/v1";
    if path != "/mcp" && !runner {
        return Err(404);
    }
    if method == "GET" {
        return Err(405);
    }
    if method != "POST" {
        return Err(405);
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines.filter(|s| !s.is_empty()) {
        let (key, value) = line.split_once(':').ok_or(400)?;
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || value.bytes().any(|b| b < 32 && b != b'\t')
        {
            return Err(400);
        }
        headers.push((key.to_ascii_lowercase(), value.trim().to_string()));
    }
    let values = |key: &str| {
        headers
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>()
    };
    if !values("origin").is_empty() || values("host") != [authority] {
        return Err(403);
    }
    let versions = values("mcp-protocol-version");
    if !runner && (versions.len() > 1 || versions.first().is_some_and(|v| !VERSIONS.contains(v))) {
        return Err(400);
    }
    let lengths = values("content-length");
    if !values("transfer-encoding").is_empty()
        || lengths.len() != 1
        || lengths[0].is_empty()
        || lengths[0].len() > if runner { 4 } else { 10 }
        || !lengths[0].bytes().all(|b| b.is_ascii_digit())
    {
        return Err(400);
    }
    let types = values("content-type");
    if types.len() != 1
        || (runner && types[0] != "application/json")
        || !types[0]
            .split(';')
            .next()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(415);
    }
    let auth = values("authorization");
    if auth.len() != 1 {
        return Err(401);
    }
    let length: usize = lengths[0].parse().map_err(|_| 413)?;
    if length == 0 || length > 8192 {
        return Err(413);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| 503)?
        .as_secs() as i64;
    let mut db = crate::doorway::lifecycle::db(root, true).map_err(|_| 503)?;
    let principal = if runner {
        let key = crate::doorway::inbox::runner_key(root).map_err(|_| 503)?;
        let expected = format!("Bearer {key}");
        if auth[0].len() != expected.len()
            || auth[0]
                .bytes()
                .zip(expected.bytes())
                .fold(0u8, |x, (a, b)| x | (a ^ b))
                != 0
        {
            return Err(401);
        }
        String::new()
    } else {
        crate::doorway::tools::authenticate(&mut db, auth[0], now).map_err(|e| match e {
            "unauthorized" => 401,
            "rate_limited" => 429,
            _ => 503,
        })?
    };
    let mut data = vec![0; length];
    let mut offset = 0;
    while offset < length {
        let remaining = deadline.checked_duration_since(Instant::now()).ok_or(400)?;
        stream.set_read_timeout(Some(remaining)).map_err(|_| 400)?;
        let n = stream.read(&mut data[offset..]).map_err(|_| 400)?;
        if n == 0 {
            return Err(400);
        }
        offset += n;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| 503)?
        .as_secs() as i64;
    let obj = serde_json::from_slice::<crate::doorway::sync::Strict>(&data)
        .map_err(|_| 400)?
        .0;
    if runner {
        return crate::doorway::authority::handle(&mut db, root, &obj, now).map(|v| (200, Some(v)));
    }
    let obj = obj
        .as_object()
        .filter(|o| o.get("jsonrpc") == Some(&json!("2.0")))
        .ok_or(400)?;
    let method = obj.get("method").and_then(Value::as_str).ok_or(400)?;
    let empty = json!({});
    let params = obj.get("params").unwrap_or(&empty);
    let params = params.as_object().ok_or(400)?;
    if method == "notifications/initialized" && !obj.contains_key("id") {
        return Ok((202, None));
    }
    let id = obj
        .get("id")
        .filter(|v| v.is_string() || v.as_i64().is_some() || v.as_u64().is_some())
        .ok_or(400)?;
    let result = match method {
        "initialize" => {
            let offered = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .ok_or(400)?;
            json!({"result":{"protocolVersion":if VERSIONS.contains(&offered){offered}else{VERSIONS[2]},"capabilities":{"tools":{}},"serverInfo":{"name":"agent-relay-doorway","version":"0.1.0"}}})
        }
        "tools/list" => {
            json!({"result":{"tools":[schema("list_profiles","List your approved profile identifiers",&[]),schema("submit_job","Request a fixed profile; waits for separate local owner approval",&["profile","requestId"]),schema("job_status","Read only your job's sanitized status",&["jobId"])]}})
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).ok_or(400)?;
            let args = params.get("arguments").unwrap_or(&empty);
            if !args.is_object() {
                return Err(400);
            }
            match crate::doorway::tools::call(&mut db, root, &principal, name, args, now, inbox) {
                Ok(value) => {
                    json!({"result":{"content":[{"type":"text","text":serde_json::to_string(&value).map_err(|_|503)?}]}})
                }
                Err("unavailable") => return Err(503),
                Err(reason) => {
                    json!({"result":{"isError":true,"content":[{"type":"text","text":reason}]}})
                }
            }
        }
        _ => json!({"error":{"code":-32601,"message":"Method not found"}}),
    };
    let mut result = result.as_object().ok_or(503)?.clone();
    result.insert("jsonrpc".into(), json!("2.0"));
    result.insert("id".into(), id.clone());
    Ok((200, Some(Value::Object(result))))
}
pub(crate) fn serve(root: &Path, port: u16, inbox: bool) -> Result<(), String> {
    if port == 0 {
        return Err("invalid doorway port".into());
    }
    unsafe { libc::umask(0o077) };
    if inbox {
        crate::doorway::authority::advertised(root)?;
        crate::doorway::inbox::runner_key(root).map_err(|_| "invalid runner credential")?;
    } else {
        crate::doorway::read::profiles(root)?;
    }
    let _ = crate::doorway::lifecycle::db(root, true)?;
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|_| "cannot bind doorway")?;
    let authority = format!("127.0.0.1:{port}");
    std::env::remove_var("AGENT_RELAY_TOKEN");
    std::env::remove_var("A2A_RELAY_TOKEN");
    println!("Local pilot listening at http://{authority}/mcp");
    let _ = std::io::stdout().flush();
    for mut stream in listener.incoming().flatten() {
        match handle(&mut stream, root, &authority, inbox) {
            Ok((code, body)) => reply(&mut stream, code, body),
            Err(code) => reply(&mut stream, code, None),
        }
    }
    Ok(())
}
