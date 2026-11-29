//! artifactd: local-only reviewable artifacts for any coding agent.

mod http;
mod store;

const USAGE: &str = "artifactd: local-only reviewable artifacts\n\nUsage: artifactd <command> [options]\n\nCommands:\n  serve   run the artifact server\n";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("--help") | Some("-h") => println!("{}", USAGE),
        Some("serve") => if let Err(error) = http::serve() { eprintln!("artifactd: {}", error); std::process::exit(1); },
        Some(other) => { eprintln!("artifactd: unknown command {}\n{}", other, USAGE); std::process::exit(2); }
    }
}
