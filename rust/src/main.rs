//! artifactd: local-only reviewable artifacts for any coding agent.
//!
//! One binary holds the service and the client. `artifactd serve` runs the two
//! loopback listeners; every other subcommand is the CLI an agent calls.

#[cfg(not(unix))]
compile_error!("artifactd supports unix targets only");

mod cli;
#[path = "../development_build.rs"]
mod development_build;
mod http;
mod store;

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use cli::*;
use store::norm_handle;

const TIMEOUT: Duration = Duration::from_secs(30);

fn usage() -> String {
    [
        "artifactd: local-only reviewable artifacts",
        "",
        "Usage: artifactd <command> [options]",
        "",
        "Commands:",
        "  serve                         run the artifact server",
        "  publish <file|-> [--title T] [--slug S] [--note N] [--new-session]",
        "  attach <slug> [--new-session]",
        "  detach <slug> [--session ID]",
        "  list | map | show <slug>",
        "  sessions <slug>",
        "  inbox <slug> [--wait S] [--all]",
        "  wait <slug> [--timeout S] [--lease S] [--all]",
        "  comments <slug> [--open] [--since N]",
        "  reply <comment-id> <body>",
        "  status <comment-id> <open|resolved> | resolve <comment-id> | reopen <comment-id>",
        "  release <comment-id>",
        "  open <slug> [--raw]",
        "  rm <slug>",
        "",
        "Options: --as @handle, --session ID (attach/detach/publish/wait),",
        "         --json (before or after the command)",
    ]
    .join("\n")
}

struct Args {
    json: bool,
    as_handle: Option<String>,
    session: Option<String>,
    positional: Vec<String>,
    flags: BTreeMap<String, String>,
}

fn parse_args(argv: &[String]) -> Args {
    let mut args = Args {
        json: false, as_handle: None, session: None, positional: Vec::new(), flags: BTreeMap::new(),
    };
    let mut index = 0;
    while index < argv.len() {
        let arg = &argv[index];
        match arg.as_str() {
            "--json" => args.json = true,
            "--as" | "--session" => {
                index += 1;
                let value = match argv.get(index) {
                    Some(value) if !value.starts_with('-') => value.clone(),
                    _ => fatal(format!("{} expects a value", arg)),
                };
                if arg == "--as" { args.as_handle = Some(value); }
                else { args.session = Some(value); }
            }
            "--open" | "--all" | "--raw" | "--new-session" | "--new" => {
                args.flags.insert(arg.trim_start_matches('-').to_string(), "1".into());
            }
            value if value.starts_with("--") => {
                index += 1;
                args.flags.insert(arg.trim_start_matches('-').to_string(),
                                  argv.get(index).cloned().unwrap_or_default());
            }
            value => args.positional.push(value.to_string()),
        }
        index += 1;
    }
    args
}

fn flag(args: &Args, key: &str) -> Option<String> {
    args.flags.get(key).cloned()
}

fn slug(args: &Args) -> String {
    match args.positional.first() {
        Some(value) if store::valid_slug(value) => value.clone(),
        Some(value) if value.trim().is_empty() => fatal("missing <slug>".into()),
        Some(value) => fatal(format!("invalid <slug> {:?}: use a-z, 0-9, dash", value)),
        None => fatal("missing <slug>".into()),
    }
}

fn new_session(args: &Args) -> bool {
    args.flags.contains_key("new-session") || args.flags.contains_key("new")
}

fn cwd() -> String {
    std::env::current_dir().map(|path| path.to_string_lossy().to_string()).unwrap_or_default()
}

/// Agents write `--json` before the command as often as after it.
fn command_index(argv: &[String]) -> (Option<usize>, bool) {
    let leading_json = argv.iter().take_while(|value| value.starts_with('-')).any(|v| v == "--json");
    let mut index = 0;
    while index < argv.len() {
        let value = argv[index].as_str();
        match value {
            "--json" | "--open" | "--all" | "--raw" | "--new-session" | "--new" => index += 1,
            other if other.starts_with('-') => index += 2,
            _ => return (Some(index), leading_json),
        }
    }
    (None, leading_json)
}

fn get(path: &str) -> Value {
    call("GET", path, None, TIMEOUT)
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() || argv.iter().take(2).any(|arg| arg == "--help" || arg == "-h") {
        println!("{}", usage());
        return;
    }
    development_build::keep_to_a_private_home().unwrap_or_else(|message| fatal(message));
    if argv[0] == "serve" {
        if let Some(extra) = argv.get(1) {
            fatal(format!("serve takes no arguments, got {:?}; set AGENT_ARTIFACTS_* variables", extra));
        }
        if let Err(error) = http::serve() {
            eprintln!("artifactd: {}", error);
            std::process::exit(1);
        }
        return;
    }
    let (index, leading_json) = command_index(&argv);
    let Some(index) = index else {
        println!("{}", usage());
        return;
    };
    let mut args = parse_args(&argv[index + 1..]);
    args.json = args.json || leading_json;
    let handle = match &args.as_handle {
        Some(value) => norm_handle(value).unwrap_or_else(|message| fatal(message)),
        None => guess_handle(),
    };
    let command = argv[index].as_str();
    let emit = |value: Value, human: String| {
        if args.json {
            println!("{}", serde_json::to_string_pretty(&value).unwrap_or_default());
        } else {
            println!("{}", human);
        }
    };

    match command {
        "list" | "map" => {
            ensure_server();
            let value = get("/v1/artifacts");
            let human = if command == "list" { fmt_list(&value) } else { fmt_map(&value) };
            emit(value, human);
        }
        "show" => {
            ensure_server();
            let value = get(&format!("/v1/artifacts/{}", slug(&args)));
            let human = fmt_show(&value);
            emit(value, human);
        }
        "sessions" => {
            ensure_server();
            let value = get(&format!("/v1/artifacts/{}/sessions", slug(&args)));
            let sessions = value.get("sessions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            let human = fmt_sessions(&sessions, value.get("origin"));
            emit(value, human);
        }
        "comments" => {
            ensure_server();
            let mut path = format!("/v1/artifacts/{}/comments", slug(&args));
            let mut query: Vec<String> = Vec::new();
            if args.flags.contains_key("open") { query.push("open=1".into()); }
            if let Some(since) = flag(&args, "since") {
                let since = since.parse::<u64>().unwrap_or_else(|_| fatal(format!("invalid --since {:?}: expected a number", since)));
                query.push(format!("since={}", since));
            }
            if !query.is_empty() { path.push('?'); path.push_str(&query.join("&")); }
            let value = get(&path);
            let human = fmt_comments(&value);
            emit(value, human);
        }
        "publish" => {
            let file = args.positional.first().cloned().unwrap_or_default();
            let html = if file == "-" {
                std::io::read_to_string(std::io::stdin()).unwrap_or_else(|error| fatal(format!("cannot read stdin ({})", error)))
            } else {
                std::fs::read_to_string(&file).unwrap_or_else(|error| fatal(format!("no such file: {} ({})", file, error)))
            };
            ensure_server();
            let artifact_slug = flag(&args, "slug").unwrap_or_default();
            if !artifact_slug.is_empty() && !store::valid_slug(&artifact_slug) {
                fatal(format!("invalid <slug> {:?}: use a-z, 0-9, dash", artifact_slug));
            }
            let session = args.session.clone().unwrap_or_else(|| {
                if artifact_slug.is_empty() {
                    // Reuse the ambient session only for the caller's own handle,
                    // as `session_for` does; otherwise the session would be
                    // attached under a different participant.
                    let ambient = if !new_session(&args) && handle == guess_handle() { guess_session() } else { None };
                    ambient.unwrap_or_else(|| format!("s-{}", store::random_hex(4)))
                } else {
                    session_for(&artifact_slug, &handle, new_session(&args))
                }
            });
            let mut body = json!({ "html": html, "as": handle, "session": session, "cwd": cwd() });
            for key in ["title", "slug", "note"] {
                if let Some(value) = flag(&args, key) { body[key] = json!(value); }
            }
            let value = call("POST", "/v1/publish", Some(&body.to_string()), Duration::from_secs(90));
            emit(value.clone(), format!(
                "published v{} · {} · as {}\nreview: {}\nraw:    {}\nopen it, comment on elements, then run:\n  artifactd wait {} --timeout 900 --as {} --json",
                int_of(&value, "version"), str_of(&value, "slug"), handle,
                str_of(&value, "url"), str_of(&value, "raw"), str_of(&value, "slug"), handle));
        }
        "attach" => {
            ensure_server();
            let slug = slug(&args);
            let session = args.session.clone().unwrap_or_else(|| session_for(&slug, &handle, new_session(&args)));
            let body = json!({ "as": handle, "session": session, "cwd": cwd() });
            let mut value = call("POST", &format!("/v1/artifacts/{}/attach", slug), Some(&body.to_string()), TIMEOUT);
            if let Some(lease) = flag(&args, "lease") {
                let lease = lease.parse::<u64>().unwrap_or_else(|_| fatal(format!("invalid --lease {:?}: expected seconds", lease)));
                let beat = json!({ "as": handle, "session": session, "lease": lease });
                let presence = call("POST", &format!("/v1/artifacts/{}/heartbeat", slug), Some(&beat.to_string()), TIMEOUT);
                value["presence"] = presence["presence"].clone();
                value["sessions"] = presence["sessions"].clone();
            }
            let sessions = value.get("sessions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            let id = value.get("session").map(|record| str_of(record, "id")).unwrap_or_default();
            emit(value.clone(), format!("attached {} as {}\n{}\n\nreview: {}",
                handle, id, fmt_sessions(&sessions, None), str_of(&value, "url")));
        }
        "detach" => {
            ensure_server();
            let slug = slug(&args);
            let listed = call("GET", &format!("/v1/artifacts/{}/sessions", slug), None, TIMEOUT);
            let sessions = listed.get("sessions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            let session = match args.session.clone() {
                Some(id) => id,
                None => {
                    let origin = listed.get("origin").map(|value| str_of(value, "session")).unwrap_or_default();
                    let path = store::state_dir().join(&slug).join("cli-sessions.json");
                    let remembered = std::fs::read_to_string(path).ok()
                        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                        .and_then(|cache| cache.get(&handle).and_then(Value::as_str).map(str::to_string));
                    remembered.filter(|id| id != &origin && sessions.iter().any(|record| str_of(record, "id") == *id))
                        .or_else(|| sessions.iter().filter(|record| str_of(record, "handle") == handle)
                            .min_by_key(|record| (str_of(record, "id") == origin,
                                !record.get("live").and_then(Value::as_bool).unwrap_or(false)))
                            .map(|record| str_of(record, "id")))
                        .unwrap_or_else(|| fatal(format!("no session for {} on {}", handle, slug)))
                }
            };
            let body = json!({ "session": session });
            let value = call("POST", &format!("/v1/artifacts/{}/detach", slug), Some(&body.to_string()), TIMEOUT);
            emit(value, format!("detached {}", session));
        }
        "wait" => {
            ensure_server();
            let slug = slug(&args);
            let total = match flag(&args, "timeout") {
                Some(value) => value.parse::<u64>().unwrap_or_else(|_| fatal(format!("invalid --timeout {:?}: expected seconds", value))),
                None => 900,
            };
            let lease = match flag(&args, "lease") {
                Some(value) => Some(value.parse::<u64>().unwrap_or_else(|_| fatal(format!("invalid --lease {:?}: expected seconds", value)))),
                None => None,
            };
            let session = args.session.clone().unwrap_or_else(|| session_for(&slug, &handle, false));
            let deadline = Instant::now().checked_add(Duration::from_secs(total)).unwrap_or_else(Instant::now);
            let mut first = true;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() && !first {
                    emit(json!({ "slug": slug, "handle": handle, "comments": [] }),
                         format!("no comments for {} on {} within {}s", handle, slug, total));
                    break;
                }
                let chunk = if total == 0 { 0 } else { remaining.as_secs().clamp(1, 30) };
                first = false;
                let mut body = json!({ "as": handle, "session": session, "wait": chunk });
                if args.flags.contains_key("all") { body["all"] = json!(true); }
                if let Some(lease) = lease { body["lease"] = json!(lease); }
                if let Some(since) = flag(&args, "since") {
                    body["since"] = json!(since.parse::<u64>().unwrap_or_else(|_| fatal(format!("invalid --since {:?}: expected a number", since))));
                }
                let value = call("POST", &format!("/v1/artifacts/{}/wait", slug),
                                 Some(&body.to_string()), Duration::from_secs(chunk + 30));
                if value.get("comments").and_then(Value::as_array).is_some_and(|list| !list.is_empty()) {
                    emit(value.clone(), fmt_inbox(&value, &handle));
                    break;
                }
            }
        }
        "reply" => {
            ensure_server();
            let id = args.positional.first().cloned().unwrap_or_default();
            let text = args.positional.iter().skip(1).cloned().collect::<Vec<_>>().join(" ");
            let body = json!({ "body": text, "author": handle });
            let value = call("POST", &format!("/v1/comments/{}/reply", id), Some(&body.to_string()), TIMEOUT);
            emit(value, format!("replied to {} as {}", id, handle));
        }
        "status" | "resolve" | "reopen" => {
            ensure_server();
            let id = args.positional.first().cloned().unwrap_or_default();
            let state = match command { "resolve" => "resolved".into(), "reopen" => "open".into(), _ => args.positional.get(1).cloned().unwrap_or_default() };
            let body = json!({ "status": state, "author": handle });
            let value = call("POST", &format!("/v1/comments/{}/status", id), Some(&body.to_string()), TIMEOUT);
            emit(value, format!("{}: {}", id, state));
        }
        "release" => {
            ensure_server();
            let id = args.positional.first().cloned().unwrap_or_default();
            let body = json!({ "author": handle });
            let value = call("POST", &format!("/v1/comments/{}/release", id), Some(&body.to_string()), TIMEOUT);
            emit(value, format!("released {} from {}", id, handle));
        }
        "open" => {
            ensure_server();
            let slug = slug(&args);
            let value = call("GET", &format!("/v1/artifacts/{}", slug), None, TIMEOUT);
            let url = if args.flags.contains_key("raw") {
                format!("{}/raw?v={}", str_of(&value, "rawBase"), int_of(&value, "currentVersion"))
            } else {
                str_of(&value, "url")
            };
            let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
            let _ = std::process::Command::new(opener).arg(&url).spawn();
            emit(json!({ "url": url.clone() }), url);
        }
        "rm" => {
            ensure_server();
            let slug = slug(&args);
            let value = call("DELETE", &format!("/v1/artifacts/{}", slug), None, TIMEOUT);
            emit(value.clone(), format!("deleted {}", str_of(&value, "deleted")));
        }
        "inbox" => {
            ensure_server();
            let slug = slug(&args);
            let total = match flag(&args, "wait") {
                Some(value) => value.parse::<u64>().unwrap_or_else(|_| fatal(format!("invalid --wait {:?}: expected seconds", value))),
                None => 0,
            };
            let session = args.session.clone().unwrap_or_else(|| session_for(&slug, &handle, false));
            let deadline = Instant::now().checked_add(Duration::from_secs(total)).unwrap_or_else(Instant::now);
            let mut last;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let chunk = if total == 0 { 0 } else { remaining.as_secs().clamp(1, 30) };
                let mut body = json!({ "as": handle, "session": session });
                if args.flags.contains_key("all") { body["all"] = json!(true); }
                for key in ["lease", "since"] {
                    if let Some(value) = flag(&args, key) {
                        body[key] = json!(value.parse::<u64>().unwrap_or_else(|_| fatal(format!("invalid --{} {:?}: expected a number", key, value))));
                    }
                }
                if chunk > 0 { body["wait"] = json!(chunk); }
                last = call("POST", &format!("/v1/artifacts/{}/wait", slug), Some(&body.to_string()), Duration::from_secs(chunk + 30));
                let empty = last.get("comments").and_then(Value::as_array).map(|list| list.is_empty()).unwrap_or(true);
                if !empty || total == 0 || Instant::now() >= deadline { break; }
            }
            let human = fmt_inbox(&last, &handle);
            emit(last, human);
        }
        other => {
            eprintln!("artifactd: unknown command {}\n{}", other, usage());
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_flags_and_positionals_in_any_order() {
        let args = parse_args(&argv(&["slug", "--as", "@codex", "--wait", "5", "--all", "--json"]));
        assert!(args.json);
        assert_eq!(args.as_handle.as_deref(), Some("@codex"));
        assert_eq!(args.positional, vec!["slug".to_string()]);
        assert_eq!(flag(&args, "wait").as_deref(), Some("5"));
        assert!(args.flags.contains_key("all"));
    }

    #[test]
    fn parses_session_and_finds_the_command() {
        let args = parse_args(&argv(&["--session", "s-1", "--open", "--since", "4"]));
        assert_eq!(args.session.as_deref(), Some("s-1"));
        assert_eq!(flag(&args, "since").as_deref(), Some("4"));
        assert_eq!(command_index(&argv(&["--json", "list"])), (Some(1), true));
        assert_eq!(command_index(&argv(&["list", "--json"])), (Some(0), false));
        // A global option and its value must not be mistaken for the command.
        assert_eq!(command_index(&argv(&["--as", "@codex", "list"])), (Some(2), false));
        assert_eq!(command_index(&argv(&["--session", "s-1", "inbox", "demo"])), (Some(2), false));
        assert_eq!(command_index(&argv(&["--json", "--since", "4", "comments", "demo"])), (Some(3), true));
        for command in ["publish", "attach", "detach", "list", "map", "show", "sessions",
                        "inbox", "wait", "comments", "reply", "status", "release", "open", "rm"] {
            assert!(usage().contains(command));
        }
    }

    #[test]
    fn finds_no_command_when_an_option_runs_past_argv() {
        assert_eq!(command_index(&argv(&["--json", "--since"])), (None, true));
        assert_eq!(command_index(&argv(&["--since"])), (None, false));
    }

    #[test]
    fn parses_write_command_flags() {
        let publish = parse_args(&argv(&[
            "page.html", "--title", "Q4 review", "--slug", "q4-review", "--note", "why",
            "--new-session", "--json",
        ]));
        assert!(publish.json);
        assert_eq!(publish.positional, vec!["page.html".to_string()]);
        assert_eq!(flag(&publish, "title").as_deref(), Some("Q4 review"));
        assert_eq!(flag(&publish, "slug").as_deref(), Some("q4-review"));
        assert_eq!(flag(&publish, "note").as_deref(), Some("why"));
        assert!(publish.flags.contains_key("new-session"));

        let wait = parse_args(&argv(&[
            "q4-review", "--timeout", "12", "--lease", "45", "--all", "--session", "s-9",
        ]));
        assert_eq!(wait.positional, vec!["q4-review".to_string()]);
        assert_eq!(flag(&wait, "timeout").as_deref(), Some("12"));
        assert_eq!(flag(&wait, "lease").as_deref(), Some("45"));
        assert_eq!(wait.session.as_deref(), Some("s-9"));
        assert!(wait.flags.contains_key("all"));

        let open = parse_args(&argv(&["q4-review", "--raw"]));
        assert!(open.flags.contains_key("raw"));

        let alias = parse_args(&argv(&["q4-review", "--new"]));
        assert!(new_session(&alias));

        let reply = parse_args(&argv(&["c-1", "fixed it", "--as", "@codex"]));
        assert_eq!(reply.positional, vec!["c-1".to_string(), "fixed it".to_string()]);
        assert_eq!(reply.as_handle.as_deref(), Some("@codex"));

        let status = parse_args(&argv(&["c-1", "resolved"]));
        assert_eq!(status.positional, vec!["c-1".to_string(), "resolved".to_string()]);
    }
}
