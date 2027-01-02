#[macro_use]
mod log;
mod release_artifact_service;
mod release_artifact_update;
#[allow(dead_code)]
mod acp_client;
mod adapter;
mod agent_options;
mod agent_view;
mod artifact_delivery;
mod artifact_tools;
mod autostart;
mod client;
mod console_data;
mod console_mutation;
mod console_server;
mod console_session;
mod conversations;
mod decision_cli;
mod decision_tools;
mod decisions;
mod delivery;
#[path = "../../development_build.rs"]
mod development_build;
mod diagnostics;
mod doorway_authority;
mod doorway_dispatch;
mod doorway_inbox;
mod doorway_lifecycle;
mod doorway_read;
mod doorway_server;
mod doorway_sync;
mod doorway_tools;
mod engine;
mod events;
mod feedback;
mod file_lock;
mod history_git;
mod install;
mod harness_setup;
mod peer_delivery;
mod peers;
mod remote_tasks;
mod http_adapter;
mod intake_queue;
mod journal;
mod ledger;
mod mcp;
mod output_store;
mod owner_tools;
mod page;
mod preferences;
mod preferences_cli;
mod project_folders;
mod project_participants;
mod projects;
mod release_activation;
mod release_consent;
mod release_coordinator;
mod pressure;
mod release_discovery;
mod release_download;
mod release_identity;
mod release_manifest;
pub(crate) mod release_metadata;
pub(crate) mod release_verify;
mod release_notices;
mod release_package_operations;
mod release_package_files;
mod release_package_swap;
mod release_previous;
mod release_proof;
mod release_schema;
mod release_snapshot;
mod release_status;
mod release_transition;
mod readiness;
mod revision;
mod sandbox;
mod service;
mod service_definition;
mod service_manager;
mod session_capability;
mod session_continuation;
mod session_resume;
mod sessions;
mod setup;
mod shared_requests;
mod skills;
mod status;
mod stores;
mod task_resources;
mod tasks;
mod team_assign;
mod team_attempt;
mod team_auth;
mod team_board;
mod team_checkpoint;
mod team_cli;
mod team_create;
mod team_db;
mod team_dispatch;
mod team_execution;
mod team_history;
mod team_lifecycle;
mod team_lead_loss;
mod team_messages;
mod team_prompt;
mod team_recovery;
mod team_resume;
mod team_snapshot;
mod team_tools;
mod team_wake;
mod team_worktree;
#[cfg(test)]
mod testing;
mod teams;
#[cfg(test)]
mod recovery_integration_tests;
mod update_drain;
mod update_gate;
mod workflow_events;
mod workflow_run;
mod workflow_spec;
mod workflows;
mod workspace;
use clap::{Args, Parser, Subcommand};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io::{self, IsTerminal}};

#[derive(Parser)]
#[command(name = "agent-relay", about = "A shared place where people and agents work together on projects")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    #[command(about = "Show what needs you, what is stuck, what runs, what is done and what you decided")]
    Status {
        #[arg(long, help = "Only this project, by its ID or exact name")]
        project: Option<String>,
        #[arg(long, default_value = status::WINDOW, help = "How far back stuck and done reach, such as 45m, 12h or 3d")]
        since: String,
        #[arg(long, help = "Print the answer as JSON on one line")]
        json: bool,
    },
    #[command(about = "Open the page that shows the status in your browser and takes your answers")]
    Open,
    #[command(about = "Ask the owner a question; it waits in agent-relay status until it has an answer")]
    Ask(decision_cli::Ask),
    #[command(about = "Answer a question in your own words; the first answer counts")]
    Answer(decision_cli::Answer),
    /// Preview, submit, poll, wait on, and save task outputs without a shell wrapper
    Tasks(tasks::TasksCli),
    #[command(about = "Read and handle the messages that wait for one agent or person")]
    Inbox(Inbox),
    #[command(about = "List past tasks or messages")]
    History(History),
    #[command(about = "Count tasks, time and tokens")]
    Usage(Filters),
    #[command(about = "Name a session, so that its tasks are easy to find again")]
    Sessions {
        #[command(subcommand)]
        action: Session,
    },
    #[command(about = "Show or change how much your agents may delegate")]
    Preferences(preferences_cli::Preferences),
    /// Report caller, daemon and worker readiness with a recovery action; never starts the relay
    Diagnose {
        #[arg(long, help = "Also check whether this agent can start")]
        agent: Option<String>,
        #[arg(long, value_parser = ["readOnly", "resume", "steer", "teamMessaging"], help = "Also check that the agent can do this")]
        require: Option<String>,
        #[arg(long, help = "Also ask the agent whether it is signed in, without running a model; only pi answers")]
        check: bool,
        #[arg(long, help = "Print the answer as JSON on one line")]
        json: bool,
    },
    /// Print the relay address, releases page, token file and checkout
    Info,
    /// Create the registry and the `agent-relay` command, and print the MCP registrations
    Setup {
        /// Also copy the agent-relay skill into each client's skill folder
        #[arg(long)]
        install_skill: bool,
        /// Discover local pi/opencode harnesses and save provider-backed profiles after confirmation
        #[arg(long)]
        configure: bool,
    },
    #[command(about = "Install this build as your relay service, or replace the running one after your yes")]
    Install {
        #[arg(long, default_value_t = 120, help = "How long the new relay may take to answer")]
        wait_seconds: u64,
    },
    #[command(about = "Go back to the version before the last install or update, after your yes; run it twice to undo it")]
    Rollback {
        #[arg(long, default_value_t = 120, help = "How long the earlier relay may take to answer")]
        wait_seconds: u64,
    },
    #[command(about = "Check for, approve and install releases")]
    Release {
        #[command(subcommand)]
        action: Release,
    },
    #[command(about = "Stop and remove the relay, the artifact service, the command and the program; keep your data")]
    Uninstall,
    #[command(about = "Run the relay in this terminal")]
    Serve,
    #[command(about = "Serve the Relay tools to a coding agent over standard input and output")]
    Mcp,
    /// Send and read team messages as a worker launched by Relay
    Team(team_cli::Team),
    #[command(about = "Serve the owner's console, a page on this computer that opens with a one-use code")]
    Console(console_server::Console),
    #[command(about = "Decide on tasks that connected apps ask for, and manage their keys")]
    Doorway(doorway_read::Doorway),
    #[command(about = "Read past tasks or usage from the files of the relay, also when it is not running")]
    Inspect(Inspect),
}
#[derive(Subcommand)]
enum Release {
    /// Fetch the approved release package, ready for prepare-native
    Download,
    /// Download, prepare and apply the approved release
    Install {
        #[arg(long, default_value_t = 120)]
        #[arg(help = "How long this step may take, 1 to 600 seconds")]
        wait_seconds: u64,
    },
    #[command(about = "Check a downloaded package and make it ready to install")]
    PrepareNative {
        #[arg(long, help = "Tag of the approved release, such as v1.2.0")]
        tag: String,
        #[arg(long, help = "Downloaded package file")]
        package: std::path::PathBuf,
        #[arg(long, help = "Downloaded identity file; needs --manifest")]
        identity: Option<std::path::PathBuf>,
        #[arg(long, help = "Downloaded manifest file; needs --identity")]
        manifest: Option<std::path::PathBuf>,
        #[arg(long, default_value_t = 120, help = "How long this step may take, 1 to 600 seconds")]
        wait_seconds: u64,
    },
    #[command(about = "Install the prepared package; the earlier program comes back if it fails")]
    ApplyNative {
        #[arg(long, help = "ID that prepare-native printed")]
        transaction_id: String,
        #[arg(long, default_value_t = 120, help = "How long this step may take, 1 to 600 seconds")]
        wait_seconds: u64,
    },
    #[command(about = "Show an update that is under way")]
    StatusNative,
    #[command(about = "Finish or undo an update that was cut off")]
    RecoverNative {
        #[arg(help = "ID from status-native")]
        transaction_id: String,
        #[arg(long, default_value_t = 120, help = "How long this step may take, 1 to 600 seconds")]
        wait_seconds: u64,
    },
    #[command(about = "Ask GitHub for a newer version, without storing anything")]
    Check {
        #[arg(long, help = "Compare with this version instead of the installed one")]
        installed: Option<String>,
        #[arg(long, help = "Also offer versions that are not final")]
        include_prereleases: bool,
    },
    #[command(about = "Show the newest known release and what you decided about it")]
    Updates {
        #[arg(long, help = "Compare with this version instead of the installed one")]
        installed: Option<String>,
        #[arg(long, help = "Folder of another installation; without it, the one this program runs from")]
        installation: Option<std::path::PathBuf>,
        #[arg(long, help = "Print the answer as JSON on one line")]
        json: bool,
        #[arg(long, help = "Look for a new release first")]
        check: bool,
    },
    #[command(about = "Put off, skip or cancel a release")]
    Notice {
        #[arg(long, value_parser = ["snooze", "skip", "cancel"], help = "snooze asks again after a day, skip never asks again for this version, cancel takes your yes back")]
        action: String,
        #[arg(long, help = "identityDigest of the release, from release updates --json")]
        identity_digest: String,
        #[arg(long, help = "Folder of another installation; without it, the one this program runs from")]
        installation: Option<std::path::PathBuf>,
    },
    #[command(about = "Say yes to a release; installs nothing")]
    ApproveRelease {
        #[arg(long, help = "Folder of another installation; without it, the one this program runs from")]
        installation: Option<std::path::PathBuf>,
        #[arg(long, help = "identityDigest of the release; without it, the one that waits for your answer")]
        identity_digest: Option<String>,
    },
    #[command(about = "Look for new releases from time to time")]
    UpdatesEnable {
        #[arg(long, help = "Folder of another installation; without it, the one this program runs from")]
        installation: Option<std::path::PathBuf>,
    },
    #[command(about = "Stop looking for new releases")]
    UpdatesDisable {
        #[arg(long, help = "Folder of another installation; without it, the one this program runs from")]
        installation: Option<std::path::PathBuf>,
    },
}
#[derive(Args)]
struct Inbox {
    #[arg(value_parser=["peek","claim","ack","release"], help = "peek only reads, claim takes messages for a while, ack marks one as handled, release gives one back")]
    action: String,
    #[arg(long = "as", help = "Whose messages: the ID of an agent or person")]
    recipient: String,
    #[arg(long, help = "At most this many messages")]
    limit: Option<u32>,
    #[arg(long, help = "Seconds until an unhandled message can be claimed again, 2 to 300; only for claim")]
    lease: Option<u32>,
    #[arg(long, value_parser=["team","artifact"], help = "Where the message is from; only for ack and release")]
    surface: Option<String>,
    #[arg(long, help = "sourceId of the message; only for ack and release")]
    source_id: Option<String>,
    #[arg(long, help = "ID of the message; only for ack and release")]
    id: Option<String>,
    #[arg(long, help = "Receipt that claim gave; only for ack and release")]
    receipt: Option<String>,
    #[arg(long, help = "Read the receipt from standard input")]
    receipt_stdin: bool,
    #[arg(long, help = "Print the answer as JSON on one line")]
    json: bool,
}
#[derive(Args)]
struct Filters {
    #[arg(long, help = "Only this task")]
    task_id: Option<String>,
    #[arg(long, help = "Only this task and the tasks that came from it")]
    root_task_id: Option<String>,
    #[arg(long, help = "Only this session, by its ID")]
    session_id: Option<String>,
    #[arg(long, help = "Only this agent")]
    agent_id: Option<String>,
    #[arg(long, help = "Only this workflow")]
    workflow_id: Option<String>,
    #[arg(long, help = "Only this team")]
    team_id: Option<String>,
    #[arg(long, help = "Only tasks with this status, such as running or failed")]
    status: Option<String>,
    #[arg(long, help = "Print the answer as JSON on one line")]
    json: bool,
}
#[derive(Args)]
struct History {
    #[arg(value_parser=["tasks","conversations"], help = "What to list")]
    kind: String,
    #[command(flatten)]
    filters: Filters,
    #[arg(long, help = "Only messages on this artifact")]
    slug: Option<String>,
    #[arg(long, help = "Only this conversation")]
    thread_id: Option<String>,
    #[arg(long, help = "Only messages from here: team or artifact")]
    surface: Option<String>,
    #[arg(long, help = "Only messages to this agent or person")]
    recipient: Option<String>,
    #[arg(long, help = "Only messages that nobody handled yet")]
    unread_only: bool,
    #[arg(long, help = "At most this many")]
    limit: Option<u32>,
    #[arg(long, help = "Continue after the last answer: its nextCursor")]
    cursor: Option<String>,
}
#[derive(Subcommand)]
enum Session {
    #[command(about = "Make a session with a name")]
    Create {
        #[arg(help = "Name for the session")]
        name: String,
    },
    #[command(about = "List your named sessions")]
    List {
        #[arg(help = "Only sessions with this name")]
        name: Option<String>,
    },
    #[command(about = "Change the name of a session")]
    Rename {
        #[arg(help = "ID of the session")]
        id: String,
        #[arg(help = "New name")]
        name: String,
    },
}
#[derive(Args)]
struct Inspect {
    #[arg(value_parser=["tasks","usage"], help = "What to read")]
    kind: String,
    #[command(flatten)]
    filters: Filters,
    #[arg(long, help = "At most this many")]
    limit: Option<u32>,
    #[arg(long, help = "Continue after the last answer: its nextCursor")]
    cursor: Option<String>,
}
fn filters(f: &Filters) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for (k, v) in [
        ("taskId", &f.task_id),
        ("rootTaskId", &f.root_task_id),
        ("sessionId", &f.session_id),
        ("agentId", &f.agent_id),
        ("workflowId", &f.workflow_id),
        ("teamId", &f.team_id),
        ("status", &f.status),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), v.clone());
        }
    }
    m
}
fn path(base: &str, m: &BTreeMap<String, String>) -> String {
    let q = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(m)
        .finish();
    if q.is_empty() {
        base.into()
    } else {
        format!("{base}?{q}")
    }
}
fn owner() -> Result<(), String> {
    if std::env::var_os("AGENT_RELAY_TEAM_TOKEN").is_some()
        || std::env::var_os("AGENT_RELAY_WORKER_TOKEN").is_some()
        || std::env::var_os("AGENT_RELAY_PARENT_TASK_ID").is_some()
    {
        Err("command is available only to the relay owner".into())
    } else {
        Ok(())
    }
}

fn ask_relay(method: &str, path: &str) -> Result<Value, String> {
    let answer = client::owner_request(method, path, None, std::time::Duration::from_secs(10));
    if let (Err(_), Ok(url)) = (&answer, client::base_url()) {
        if client::health(&url, std::time::Duration::from_secs(2)).is_none() {
            eprintln!("Relay is not running at {}.\nStart it with `agent-relay serve`, or see why with `agent-relay diagnose`.", url.as_str().trim_end_matches('/'));
            std::process::exit(1)
        }
    }
    answer.map_err(|e| if e.code.as_deref() == Some("not_found") { decision_cli::OLDER_RELAY.into() } else { e.message })
}

fn release_now() -> i64 {
    // Controlled clock only in fixture-trust owner context (see
    // release_notices); production uses the system clock.
    release_notices::release_now()
}
fn resolve_installation(p: &Option<std::path::PathBuf>) -> Result<String, String> {
    match p {
        Some(path) => release_notices::installation_id(path),
        None => release_notices::default_installation(),
    }
}
fn updates_empty_message(list: &Value) -> &'static str {
    if list["enabled"].as_bool() == Some(false) {
        "Update checks are disabled; status is unknown."
    } else if list["approved"].is_object() {
        "No pending update notice. An update has already been approved."
    } else if list["lastUpdate"]["state"] == "failed" {
        "No update is pending. The last update failed."
    } else if list["checkOutcome"].as_str() == Some("success") {
        "No update is pending. This installation is up to date."
    } else {
        "No pending update notice. Run `release updates --check` to check for updates."
    }
}
fn hint_notice_eligible(enabled: bool, visible: bool, already_notified: bool) -> bool {
    enabled && visible && !already_notified
}
fn print_updates(list: &Value) {
    let epoch = |v: &Value| v.as_i64().map(|n| n.to_string()).unwrap_or_else(|| "never".into());
    println!("Current version: {}", list["currentVersion"].as_str().unwrap_or("unknown"));
    println!(
        "Update checks: {} (last check {}, next check {})",
        if list["enabled"].as_bool().unwrap_or(true) { "on" } else { "off" },
        epoch(&list["lastCheckAt"]), epoch(&list["nextCheckAt"])
    );
    let last = &list["lastUpdate"];
    if last.is_object() {
        println!("Last update: {} {}", last["version"], last["state"]);
        if last["retryable"] == true {
            println!(
                "  It was rolled back and can be approved again: release approve-release --identity-digest {}",
                last["identityDigest"].as_str().unwrap_or("")
            );
        }
    }
    let pending = list["pending"].as_array().cloned().unwrap_or_default();
    if pending.is_empty() {
        println!("{}", updates_empty_message(list));
        return;
    }
    for notice in &pending {
        println!(
            "Update available: {} ({}) severity={} category={} state={}",
            notice["version"], notice["tag"], notice["severity"], notice["category"], notice["state"]
        );
        if !notice["notes"].as_str().unwrap_or("").is_empty() {
            println!("  notes: {}", notice["notes"]);
        }
        println!("  identity: {}", notice["identityDigest"]);
    }
    println!("Act with: release notice --action snooze|skip|cancel --identity-digest <id>");
}
/// One short TTY-only hint after a successful owner command. Never writes
/// to stdout, never fires for JSON, pipes, MCP or worker contexts.
fn maybe_hint() {
    let args: Vec<String> = std::env::args().collect();
    let worker = std::env::var_os("AGENT_RELAY_TEAM_TOKEN").is_some()
        || std::env::var_os("AGENT_RELAY_WORKER_TOKEN").is_some()
        || std::env::var_os("AGENT_RELAY_PARENT_TASK_ID").is_some();
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return;
    }
    if args.get(1).is_some_and(|a| a == "team") {
        return;
    }
    let (Ok(state), Ok(installation)) = (release_notices::owner_state_dir(), release_notices::default_installation()) else { return };
    let Ok(list) = release_notices::list_notice(&state, &installation, revision::VERSION, release_now()) else { return };
    let pending = list["pending"].as_array().cloned().unwrap_or_default();
    let first = pending.iter().find(|n| {
        hint_notice_eligible(
            list["enabled"].as_bool().unwrap_or(true),
            n["visible"].as_bool().unwrap_or(false),
            !n["lastNotifiedAt"].is_null(),
        )
    });
    let explicit_json = args.iter().any(|a| a == "--json");
    let is_mcp = args.iter().any(|a| a == "mcp");
    if !release_notices::should_hint(true, true, explicit_json, is_mcp, worker, first.is_some()) {
        return;
    }
    let notice = first.unwrap();
    if !matches!(release_notices::mark_notified(&state, &installation, notice["identityDigest"].as_str().unwrap_or(""), release_now()), Ok(true)) { return; }
    eprintln!(
        "Update available: {} {} - run `agent-relay release updates`.",
        notice["version"].as_str().unwrap_or("unknown"),
        notice["tag"].as_str().unwrap_or("unknown")
    );
}

fn native_wait(seconds: u64) -> Result<std::time::Duration, String> {
    if !(1..=600).contains(&seconds) {
        return Err("--wait-seconds must be between 1 and 600".into());
    }
    Ok(std::time::Duration::from_secs(seconds))
}
fn run() -> Result<(), String> {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            // Parser diagnostics repeat rejected arguments, which may contain a mistaken credential.
            if std::env::args_os().nth(1).is_some_and(|a| a == "team")
                && !matches!(
                    e.kind(),
                    clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
                )
            {
                return Err("invalid team command; run agent-relay team --help for usage".into());
            }
            e.exit()
        }
    };
    development_build::keep_to_a_private_home()?;
    run_with(cli)
}
fn check_release(
    installed: &str,
    include_prereleases: bool,
    fetch: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    release_discovery::validate_installed(installed)?;
    let releases = fetch()?;
    release_discovery::discover(installed, include_prereleases, &releases)
}
fn installed_or_this(installed: Option<String>) -> String {
    installed.unwrap_or_else(|| revision::VERSION.to_owned())
}
fn run_with(c: Cli) -> Result<(), String> {
    let (value, pretty) = match c.command {
        Command::Team(team) => {
            print_value(&team.run()?, false);
            return Ok(());
        }
        Command::Info => {
            print!("{}", client::info(&std::env::current_exe().map_err(|e| e.to_string())?));
            return Ok(());
        }
        Command::Release {
            action: Release::Download,
        } => {
            owner()?;
            (release_download::download()?, false)
        }
        Command::Release {
            action: Release::Install { wait_seconds },
        } => {
            owner()?;
            (release_download::install(native_wait(wait_seconds)?)?, false)
        }
        Command::Release {
            action: Release::PrepareNative { tag, package, identity, manifest, wait_seconds },
        } => {
            owner()?;
            let metadata = match (identity, manifest) {
                (Some(identity), Some(manifest)) => {
                    let raw_identity = release_status::read(&identity, 64 * 1024)?.ok_or("identity file is missing")?;
                    let raw_manifest = release_status::read(&manifest, 512 * 1024)?.ok_or("manifest file is missing")?;
                    Some((release_identity::binding::parse(&raw_identity)?, raw_manifest))
                }
                (None, None) => None,
                _ => return Err("--identity and --manifest must be given together".into()),
            };
            (release_package_operations::prepare_native(&tag, &package, metadata, native_wait(wait_seconds)?)?, false)
        }
        Command::Release {
            action: Release::ApplyNative { transaction_id, wait_seconds },
        } => {
            owner()?;
            let deadline = native_wait(wait_seconds)?;
            (release_package_operations::activate_native(&transaction_id, deadline)?, false)
        }
        Command::Release {
            action: Release::StatusNative,
        } => {
            owner()?;
            (release_package_operations::status_native()?, false)
        }
        Command::Release {
            action: Release::RecoverNative { transaction_id, wait_seconds },
        } => {
            owner()?;
            let deadline = native_wait(wait_seconds)?;
            (release_package_operations::recover_native(&transaction_id, deadline)?, false)
        }
        Command::Release {
            action:
                Release::Check {
                    installed,
                    include_prereleases,
                },
        } => {
            owner()?;
            let installed = installed_or_this(installed);
            (
                check_release(&installed, include_prereleases, release_discovery::fetch_releases)?,
                false,
            )
        }
        Command::Release {
            action: Release::Updates { installed, installation, json, check },
        } => {
            owner()?;
            let installation = resolve_installation(&installation)?;
            let installed = installed_or_this(installed);
            let state = release_notices::owner_state_dir()?;
            let now = release_now();
            if check {
                // Signed-metadata-only check: Lane A verification inside
                // `run_signed_check` stores notices; no package bytes are
                // fetched before consent and unsigned listings store nothing.
                let outcome = release_notices::run_signed_check(&state, &installation, &installed, "cli", now)?;
                match outcome["outcome"].as_str().unwrap_or("") {
                    "success" => {
                        let mut list = release_notices::list_notice(&state, &installation, &installed, now)?;
                        list["checkOutcome"] = json!("success");
                        list["releasesSeen"] = outcome["releasesSeen"].clone();
                        list["skipped"] = outcome["skipped"].clone();
                        if json {
                            println!("{}", serde_json::to_string(&list).unwrap_or_default());
                        } else {
                            print_updates(&list);
                            for release in list["skipped"].as_array().into_iter().flatten() {
                                println!("Skipped {}: {}", release["tag"], release["error"]);
                            }
                            println!("Check outcome: success.");
                        }
                    }
                    "failure" => {
                        let e = outcome["error"].as_str().unwrap_or("update check failed");
                        if json {
                            println!("{}", json!({"outcome":"failure","error":e}));
                        } else {
                            println!("Update check failed: {e}");
                        }
                    }
                    "in_progress" if json => println!("{}", json!({"outcome":"in_progress"})),
                    "not_due" if json => println!("{}", json!({"outcome":"not_due"})),
                    "disabled" if json => println!("{}", json!({"outcome":"disabled"})),
                    "backoff" if json => println!("{}", json!({"outcome":"backoff"})),
                    "in_progress" => println!("An update check is already in progress."),
                    "not_due" => println!("No update check is due yet."),
                    "disabled" => println!("Update checks are disabled."),
                    "backoff" => println!("Update checks are in backoff after failures."),
                    other => return Err(format!("unexpected update check outcome: {other}")),
                }
                return Ok(());
            }
            let list = release_notices::list_notice(&state, &installation, &installed, now)?;
            if json {
                println!("{}", serde_json::to_string(&list).unwrap_or_default());
            } else {
                print_updates(&list);
            }
            return Ok(());
        }
        Command::Release {
            action: Release::Notice { action, identity_digest, installation },
        } => {
            owner()?;
            let installation = resolve_installation(&installation)?;
            let state = release_notices::owner_state_dir()?;
            let now = release_now();
            let updated = match action.as_str() {
                "snooze" => release_notices::snooze(&state, &installation, &identity_digest, now, release_notices::Surface::Cli)?,
                "skip" => release_notices::skip_version(&state, &installation, &identity_digest, now, release_notices::Surface::Cli)?,
                _ => release_notices::cancel_release(&state, &installation, &identity_digest, now, release_notices::Surface::Cli)?,
            };
            println!("Release {}: state={}", updated["version"], updated["state"]);
            return Ok(());
        }
        Command::Release {
            action: Release::ApproveRelease { installation, identity_digest },
        } => {
            owner()?;
            let installation = resolve_installation(&installation)?;
            let state = release_notices::owner_state_dir()?;
            let now = release_now();
            let digest = match identity_digest {
                Some(d) => d,
                None => {
                    let list = release_notices::list_notice(&state, &installation, revision::VERSION, now)?;
                    let first = list["pending"].as_array().and_then(|p| p.first())
                        .and_then(|n| n["identityDigest"].as_str().map(str::to_owned));
                    first.ok_or("no pending release to approve; run `release updates` first")?
                }
            };
            release_notices::require_newer(&state, &installation, &digest, revision::VERSION)?;
            let cand = release_notices::pending_candidate(&state, &installation, &digest)?;
            let approval = release_consent::approve_release(&state, &installation, &cand, now)?;
            println!("Consent recorded for {} ({}). Nothing was installed.", approval.version, approval.identity_digest);
            return Ok(());
        }
        Command::Release {
            action: Release::UpdatesEnable { installation },
        } => {
            owner()?;
            let installation = resolve_installation(&installation)?;
            release_notices::set_enabled(&release_notices::owner_state_dir()?, &installation, true, release_now(), None)?;
            println!("Update checks enabled.");
            return Ok(());
        }
        Command::Release {
            action: Release::UpdatesDisable { installation },
        } => {
            owner()?;
            let installation = resolve_installation(&installation)?;
            release_notices::set_enabled(&release_notices::owner_state_dir()?, &installation, false, release_now(), None)?;
            println!("Update checks disabled.");
            return Ok(());
        }
        Command::Serve => {
            owner()?;
            if let Err(e) = service::run() {
                log!("{e}");
                std::process::exit(2)
            }
            return Ok(());
        }
        Command::Inbox(a) => {
            owner()?;
            let mut b = json!({"recipient":a.recipient});
            if a.action == "peek" || a.action == "claim" {
                if a.limit == Some(0) {
                    return Err("--limit must be positive".into());
                }
                if let Some(n) = a.limit {
                    b["limit"] = json!(n)
                }
                if let Some(n) = a.lease {
                    if a.action != "claim" || !(2..=300).contains(&n) {
                        return Err("invalid --lease".into());
                    }
                    b["lease"] = json!(n)
                }
                if a.surface.is_some()
                    || a.source_id.is_some()
                    || a.id.is_some()
                    || a.receipt.is_some()
                    || a.receipt_stdin
                {
                    return Err("delivery fields require ack or release".into());
                }
            } else {
                if a.limit.is_some() || a.lease.is_some() || a.receipt.is_some() && a.receipt_stdin
                {
                    return Err("invalid delivery options".into());
                }
                let receipt = if a.receipt_stdin {
                    let mut s = String::new();
                    io::stdin().read_line(&mut s).map_err(|e| e.to_string())?;
                    Some(s.trim().to_owned())
                } else {
                    a.receipt
                };
                for (k, v) in [
                    ("surface", a.surface),
                    ("sourceId", a.source_id),
                    ("id", a.id),
                    ("receipt", receipt),
                ] {
                    b[k] = json!(v
                        .filter(|x| !x.is_empty())
                        .ok_or("missing delivery field")?)
                }
            }
            (
                client::request("POST", &format!("/v1/inbox/{}", a.action), Some(&b))?,
                !a.json,
            )
        }
        Command::History(a) => {
            owner()?;
            let mut m = filters(&a.filters);
            if a.kind == "tasks"
                && (a.slug.is_some()
                    || a.thread_id.is_some()
                    || a.surface.is_some()
                    || a.recipient.is_some()
                    || a.unread_only)
            {
                return Err("conversation filters require history conversations".into());
            }
            if a.kind == "conversations"
                && (a.filters.task_id.is_some()
                    || a.filters.root_task_id.is_some()
                    || a.filters.session_id.is_some()
                    || a.filters.agent_id.is_some()
                    || a.filters.workflow_id.is_some()
                    || a.filters.status.is_some())
            {
                return Err("task filters require history tasks".into());
            }
            for (k, v) in [
                ("slug", a.slug),
                ("threadId", a.thread_id),
                ("surface", a.surface),
                ("recipient", a.recipient),
                ("cursor", a.cursor),
            ] {
                if let Some(v) = v {
                    m.insert(k.into(), v);
                }
            }
            if a.unread_only {
                m.insert("unreadOnly".into(), "true".into());
            }
            if let Some(n) = a.limit {
                if n == 0 {
                    return Err("limit must be positive".into());
                }
                m.insert("limit".into(), n.to_string());
            }
            (
                client::request("GET", &path(&format!("/v1/history/{}", a.kind), &m), None)?,
                !a.filters.json,
            )
        }
        Command::Usage(f) => {
            owner()?;
            (
                client::request("GET", &path("/v1/history/usage", &filters(&f)), None)?,
                !f.json,
            )
        }
        Command::Sessions { action } => {
            owner()?;
            match action {
                Session::Create { name } => (
                    client::request("POST", "/v1/sessions", Some(&json!({"name":name})))?,
                    false,
                ),
                Session::List { name } => {
                    let mut m = BTreeMap::new();
                    if let Some(n) = name {
                        m.insert("name".into(), n);
                    }
                    (
                        client::request("GET", &path("/v1/sessions", &m), None)?,
                        false,
                    )
                }
                Session::Rename { id, name } => {
                    let id: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
                    (
                        client::request(
                            "POST",
                            &format!("/v1/sessions/{id}/rename"),
                            Some(&json!({"name":name})),
                        )?,
                        false,
                    )
                }
            }
        }
        Command::Console(args) => {
            owner()?;
            console_server::serve(args)?;
            return Ok(());
        }
        Command::Doorway(args) => {
            owner()?;
            match doorway_read::run(args)? {
                Some(value) => (value, true),
                None => return Ok(()),
            }
        }
        Command::Ask(ask) => return ask.run(),
        Command::Answer(answer) => return answer.run(),
        Command::Open => {
            owner()?;
            let issued = ask_relay("POST", page::CODES_PATH)?;
            return page::open(issued["code"].as_str().ok_or(decision_cli::OLDER_RELAY)?);
        }
        Command::Status { project, since, json } => {
            if decision_cli::in_a_worker() {
                return decision_cli::status(project.is_some() || since != status::WINDOW, json);
            }
            owner()?;
            let mut query = BTreeMap::from([("since".to_owned(), since.clone())]);
            query.extend(project.map(|project| ("project".to_owned(), project)));
            let answer = ask_relay("GET", &path("/v1/status", &query))?;
            if answer["needsYou"].is_null() {
                return Err(decision_cli::OLDER_RELAY.into());
            }
            if !json {
                print!("{}", status::render(&answer, &since));
                return Ok(());
            }
            (answer, false)
        }
        Command::Diagnose { agent, require, check, json } => {
            owner()?;
            let report = diagnostics::diagnose(agent.as_deref(), require.as_deref(), check);
            if json {
                println!("{report}");
            } else {
                print!("{}", diagnostics::render(&report));
            }
            return Ok(());
        }
        Command::Preferences(p) => {
            preferences_cli::run(p)?;
            return Ok(());
        }
        Command::Tasks(t) => {
            tasks::run_cli(t)?;
            return Ok(());
        }
        Command::Setup { install_skill, configure } => {
            owner()?;
            if configure {
                harness_setup::run()?;
            } else {
                setup::run(install_skill)?;
            }
            return Ok(());
        }
        Command::Install { wait_seconds } => {
            owner()?;
            return install::install(native_wait(wait_seconds)?);
        }
        Command::Rollback { wait_seconds } => {
            owner()?;
            return install::rollback(native_wait(wait_seconds)?);
        }
        Command::Uninstall => {
            owner()?;
            return install::uninstall();
        }
        Command::Mcp => {
            let participant = match std::env::var_os("AGENT_RELAY_TEAM_TOKEN") {
                Some(v) if v.to_string_lossy().trim().is_empty() => {
                    return Err("empty team token".into())
                }
                Some(_) => true,
                None => false,
            };
            let owner = if participant {
                false
            } else {
                !client::worker_context()?
            };
            autostart::enable();
            mcp::run(owner, participant)?;
            return Ok(());
        }
        Command::Inspect(a) => {
            owner()?;
            let mut m = filters(&a.filters);
            if let Some(n) = a.limit {
                m.insert("limit".into(), n.to_string());
            }
            if let Some(c) = a.cursor {
                m.insert("cursor".into(), c);
            }
            (ledger::query(&a.kind, &m)?, !a.filters.json)
        }
    };
    print_value(&value, pretty);
    Ok(())
}
fn print_value(v: &Value, pretty: bool) {
    println!(
        "{}",
        if pretty {
            serde_json::to_string_pretty(v)
        } else {
            serde_json::to_string(v)
        }
        .unwrap()
    );
}
fn main() {
    let result = run();
    if result.is_ok() {
        maybe_hint();
    }
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(2)
    }
}

#[cfg(test)]
mod help_tests {
    use super::*;
    use clap::CommandFactory;

    fn missing(command: &clap::Command, path: &str, found: &mut Vec<String>) {
        for argument in command.get_arguments().filter(|argument| argument.get_help().is_none()) {
            found.push(format!("{path} {argument}"));
        }
        for command in command.get_subcommands().filter(|command| !command.is_hide_set()) {
            let path = format!("{path} {}", command.get_name());
            if command.get_about().is_none() {
                found.push(path.clone());
            }
            missing(command, &path, found);
        }
    }

    #[test]
    fn help_says_what_each_command_and_option_does() {
        let (mut command, mut found) = (Cli::command(), Vec::new());
        command.build();
        missing(&command, "agent-relay", &mut found);
        assert!(found.is_empty(), "no help for:\n{}", found.join("\n"));
    }
}

#[cfg(test)]
mod release_command_tests {
    use super::*;
    // Stops short of `run_with`, whose owner gate reads the caller's environment.
    #[test]
    fn check_dispatch_includes_prereleases() {
        let cli = Cli::try_parse_from([
            "agent-relay",
            "release",
            "check",
            "--installed",
            "1.0.0",
            "--include-prereleases",
        ])
        .unwrap();
        let Command::Release {
            action:
                Release::Check {
                    installed,
                    include_prereleases,
                },
        } = cli.command
        else {
            panic!("not a release check");
        };
        let releases = json!([{ "tag_name": "v1.1.0-rc.1", "draft": false, "prerelease": true, "html_url": "https://github.com/Ami-Khokhar/agent-relay/releases/tag/v1.1.0-rc.1" }]);
        let offer = check_release(installed.as_deref().unwrap(), include_prereleases, || Ok(releases)).unwrap();
        assert_eq!(offer["version"], "v1.1.0-rc.1");
    }

    #[test]
    fn check_defaults_to_embedded_installed_version() {
        let cli = Cli::try_parse_from(["agent-relay", "release", "check"]).unwrap();
        let Command::Release { action: Release::Check { installed, .. } } = cli.command else {
            panic!("not a release check");
        };
        assert_eq!(installed_or_this(installed), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn empty_updates_only_claim_up_to_date_after_successful_enabled_check() {
        let base = json!({"enabled": true, "pending": [], "approved": null});
        assert!(updates_empty_message(&base).contains("Run `release updates --check`"));
        assert!(updates_empty_message(&json!({"enabled": false, "pending": []})).contains("disabled"));
        assert!(updates_empty_message(&json!({"enabled": true, "pending": [], "checkOutcome": "failure"})).contains("Run `release updates --check`"));
        assert!(updates_empty_message(&json!({"enabled": true, "pending": [], "checkOutcome": "success"})).contains("up to date"));
        assert!(updates_empty_message(&json!({"enabled": true, "pending": [], "approved": {"version":"1.2.0"}})).contains("approved"));
    }

    #[test]
    fn tty_hint_suppresses_disabled_and_previously_notified_notices() {
        assert!(!hint_notice_eligible(false, true, false));
        assert!(!hint_notice_eligible(true, true, true));
        assert!(hint_notice_eligible(true, true, false));
    }
}
