//! artifactd: local-only reviewable artifacts for any coding agent.
//!
//! One binary holds the service and the client. `artifactd serve` runs the two
//! loopback listeners; every other subcommand is the CLI an agent calls.

mod cli;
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
        "  list | map | show <slug>",
        "  sessions <slug>",
        "  inbox <slug> [--wait S] [--all]",
        "  comments <slug> [--open] [--since N]",
        "",
        "Options: --as @handle, --session ID, --json (before or after the command)",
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
                if arg == "--as" { args.as_handle = argv.get(index).cloned(); }
                else { args.session = argv.get(index).cloned(); }
            }
            "--open" | "--all" => {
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
    args.positional.first().cloned().unwrap_or_default()
}

/// Agents write `--json` before the command as often as after it.
fn command_index(argv: &[String]) -> (Option<usize>, bool) {
    let leading_json = argv.iter().take_while(|value| value.starts_with('-')).any(|v| v == "--json");
    (argv.iter().position(|value| !value.starts_with('-')), leading_json)
}

fn get(path: &str) -> Value {
    call("GET", path, None, TIMEOUT)
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() || argv[0] == "--help" || argv[0] == "-h" {
        println!("{}", usage());
        return;
    }
    if argv[0] == "serve" {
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
            let sessions: Vec<Value> = value.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default();
            let human = fmt_sessions(&sessions, value.get("origin"));
            emit(value, human);
        }
        "comments" => {
            ensure_server();
            let mut path = format!("/v1/artifacts/{}/comments", slug(&args));
            let mut query: Vec<String> = Vec::new();
            if args.flags.contains_key("open") { query.push("open=1".into()); }
            if let Some(since) = flag(&args, "since") { query.push(format!("since={}", since)); }
            if !query.is_empty() { path.push('?'); path.push_str(&query.join("&")); }
            let value = get(&path);
            let human = fmt_comments(&value);
            emit(value, human);
        }
        "inbox" => {
            ensure_server();
            let slug = slug(&args);
            let total = flag(&args, "wait").and_then(|value| value.parse::<u64>().ok()).unwrap_or(0);
            let include_all = args.flags.contains_key("all");
            let deadline = Instant::now().checked_add(Duration::from_secs(total)).unwrap_or_else(Instant::now);
            let mut last = json!({ "slug": slug, "handle": handle, "comments": [] });
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let chunk = if total == 0 { 0 } else { remaining.as_secs().clamp(1, 30) };
                let mut path = format!("/v1/artifacts/{}/inbox?as={}", slug, handle);
                if include_all { path.push_str("&all=1"); }
                if chunk > 0 { path.push_str(&format!("&wait={}", chunk)); }
                let value = call_allowing_404(&path, Duration::from_secs(chunk + 30));
                let empty = value.get("comments").and_then(Value::as_array).map(|list| list.is_empty()).unwrap_or(true);
                last = value;
                if !empty || total == 0 || Instant::now() >= deadline { break; }
            }
            let human = fmt_inbox(&last, &handle);
            emit(last, human);
        }
        other => {
            eprintln!("artifact: unknown command {}\n{}", other, usage());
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
        for command in ["list", "map", "show", "sessions", "inbox", "comments"] {
            assert!(usage().contains(command));
        }
    }
}
