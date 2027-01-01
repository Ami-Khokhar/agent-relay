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
mod delivery;
mod diagnostics;
mod doorway_authority;
mod doorway_dispatch;
mod doorway_inbox;
mod doorway_lifecycle;
mod doorway_pin;
mod doorway_read;
mod doorway_server;
mod doorway_sync;
mod doorway_tools;
mod engine;
mod events;
mod feedback;
mod file_lock;
mod history_git;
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
mod preferences;
mod preferences_cli;
mod project_participants;
mod projects;
mod release_abort;
mod release_activation;
mod release_checkout;
mod release_consent;
mod release_coordinator;
mod release_definition;
mod pressure;
mod release_discovery;
mod release_download;
mod release_drain;
mod release_identity;
mod release_inventory;
mod release_manifest;
#[allow(dead_code)]
pub(crate) mod release_metadata;
#[allow(dead_code)]
pub(crate) mod release_verify;
#[allow(dead_code)]
mod release_native_restart;
mod release_native_service;
mod release_notices;
mod release_operations;
mod release_package_operations;
#[allow(dead_code)]
mod release_package_files;
#[allow(dead_code)]
mod release_package_swap;
mod release_prepare;
mod release_proof;
mod release_receipt;
mod release_running;
mod release_schema;
mod release_service;
mod release_snapshot;
mod release_stage;
mod release_status;
mod release_transition;
mod readiness;
mod revision;
mod sandbox;
mod service;
mod session_capability;
mod session_continuation;
mod session_resume;
mod session_service;
mod sessions;
mod setup;
mod shared_requests;
mod skills;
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
#[command(name = "agent-relay", about = "Local relay client")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Console(console_server::Console),
    Doorway(doorway_read::Doorway),
    Serve,
    Inbox(Inbox),
    /// Send and read team messages as a worker launched by Relay
    Team(team_cli::Team),
    History(History),
    Usage(Filters),
    Sessions {
        #[command(subcommand)]
        action: Session,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Report caller, daemon and worker readiness with a recovery action; never starts the relay
    Diagnose {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long, value_parser = ["readOnly", "resume", "steer", "teamMessaging"])]
        require: Option<String>,
        #[arg(long)]
        check: bool,
        #[arg(long)]
        json: bool,
    },
    Inspect(Inspect),
    Mcp,
    /// Create the registry and the `agent-relay` command, and print the MCP registrations
    Setup {
        /// Also copy the agent-relay skill into each client's skill folder
        #[arg(long)]
        install_skill: bool,
        /// Discover local pi/opencode harnesses and save provider-backed profiles after confirmation
        #[arg(long)]
        configure: bool,
    },
    Preferences(preferences_cli::Preferences),
    /// Preview, submit, poll, wait on, and save task outputs without a shell wrapper
    Tasks(tasks::TasksCli),
    Release {
        #[command(subcommand)]
        action: Release,
    },
    /// Print the relay address, releases page, token file and checkout
    Info,
    /// Print the pin that binds a doorway profile to this worker and workspace
    DoorwayPin { agent_id: String, cwd: String },
}
#[derive(Subcommand)]
enum Release {
    InspectNativeService,
    CheckRunning,
    Activate {
        #[arg(long)]
        transaction_id: String,
        #[arg(long)]
        installation: std::path::PathBuf,
    },
    Recover {
        transaction_id: String,
    },
    RecoverAbort {
        transaction_id: String,
    },
    Status,
    /// Fetch the approved release package, ready for prepare-native
    Download,
    /// Download, prepare and apply the approved release
    Install {
        #[arg(long, default_value_t = 120)]
        wait_seconds: u64,
    },
    PrepareNative {
        #[arg(long)]
        tag: String,
        #[arg(long)]
        package: std::path::PathBuf,
        #[arg(long)]
        identity: Option<std::path::PathBuf>,
        #[arg(long)]
        manifest: Option<std::path::PathBuf>,
        #[arg(long, default_value_t = 120)]
        wait_seconds: u64,
    },
    ApplyNative {
        #[arg(long)]
        transaction_id: String,
        #[arg(long, default_value_t = 120)]
        wait_seconds: u64,
    },
    StatusNative,
    RecoverNative {
        transaction_id: String,
        #[arg(long, default_value_t = 120)]
        wait_seconds: u64,
    },
    Prepare {
        #[arg(long)]
        stage: std::path::PathBuf,
        #[arg(long)]
        installation: std::path::PathBuf,
        #[arg(long)]
        tag: String,
    },
    RehearseDrain {
        #[arg(long)]
        stage: std::path::PathBuf,
        #[arg(long)]
        installation: std::path::PathBuf,
        #[arg(long)]
        transaction_id: Option<String>,
    },
    Stage {
        #[arg(long)]
        tag: String,
        #[arg(long)]
        installation: std::path::PathBuf,
    },
    Approve {
        #[arg(long)]
        tag: String,
        #[arg(long)]
        installation: std::path::PathBuf,
    },
    Inspect {
        #[arg(long)]
        tag: String,
    },
    VerifyInventory {
        #[arg(long)]
        stage: std::path::PathBuf,
        #[arg(long)]
        tag: String,
        #[arg(long)]
        commit: String,
    },
    ValidateManifest {
        #[arg(long)]
        tag: String,
        #[arg(long)]
        commit: String,
    },
    VerifyReceipt {
        #[arg(long)]
        stage: std::path::PathBuf,
    },
    VerifyStage {
        #[arg(long)]
        stage: std::path::PathBuf,
        #[arg(long)]
        commit: String,
        #[arg(long)]
        tag: String,
    },
    InspectCheckout {
        #[arg(long)]
        installation: std::path::PathBuf,
    },
    Check {
        #[arg(long)]
        installed: Option<String>,
        #[arg(long)]
        include_prereleases: bool,
    },
    Discover {
        #[arg(long)]
        installed: String,
        #[arg(long)]
        include_prereleases: bool,
    },
    Updates {
        #[arg(long)]
        installed: Option<String>,
        #[arg(long)]
        installation: Option<std::path::PathBuf>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        check: bool,
    },
    Notice {
        #[arg(long, value_parser = ["snooze", "skip", "cancel"])]
        action: String,
        #[arg(long)]
        identity_digest: String,
        #[arg(long)]
        installation: Option<std::path::PathBuf>,
    },
    ApproveRelease {
        #[arg(long)]
        installation: Option<std::path::PathBuf>,
        #[arg(long)]
        identity_digest: Option<String>,
    },
    UpdatesEnable {
        #[arg(long)]
        installation: Option<std::path::PathBuf>,
    },
    UpdatesDisable {
        #[arg(long)]
        installation: Option<std::path::PathBuf>,
    },
}
#[derive(Args)]
struct Inbox {
    #[arg(value_parser=["peek","claim","ack","release"])]
    action: String,
    #[arg(long = "as")]
    recipient: String,
    #[arg(long)]
    limit: Option<u32>,
    #[arg(long)]
    lease: Option<u32>,
    #[arg(long, value_parser=["team","artifact"])]
    surface: Option<String>,
    #[arg(long)]
    source_id: Option<String>,
    #[arg(long)]
    id: Option<String>,
    #[arg(long)]
    receipt: Option<String>,
    #[arg(long)]
    receipt_stdin: bool,
    #[arg(long)]
    json: bool,
}
#[derive(Args)]
struct Filters {
    #[arg(long)]
    task_id: Option<String>,
    #[arg(long)]
    root_task_id: Option<String>,
    #[arg(long)]
    session_id: Option<String>,
    #[arg(long)]
    agent_id: Option<String>,
    #[arg(long)]
    workflow_id: Option<String>,
    #[arg(long)]
    team_id: Option<String>,
    #[arg(long)]
    status: Option<String>,
    #[arg(long)]
    json: bool,
}
#[derive(Args)]
struct History {
    #[arg(value_parser=["tasks","conversations"])]
    kind: String,
    #[command(flatten)]
    filters: Filters,
    #[arg(long)]
    slug: Option<String>,
    #[arg(long)]
    thread_id: Option<String>,
    #[arg(long)]
    surface: Option<String>,
    #[arg(long)]
    recipient: Option<String>,
    #[arg(long)]
    unread_only: bool,
    #[arg(long)]
    limit: Option<u32>,
    #[arg(long)]
    cursor: Option<String>,
}
#[derive(Subcommand)]
enum Session {
    /// Run the owner-only local session service in the foreground
    Service {
        #[arg(long)]
        socket: Option<std::path::PathBuf>,
        /// Run only this configured agent as a persistent ACP stdio session
        #[arg(long)]
        acp_agent: Option<String>,
    },
    Create { name: String },
    List { name: Option<String> },
    Rename { id: String, name: String },
}
#[derive(Args)]
struct Inspect {
    #[arg(value_parser=["tasks","usage"])]
    kind: String,
    #[command(flatten)]
    filters: Filters,
    #[arg(long)]
    limit: Option<u32>,
    #[arg(long)]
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
    let Ok(installed) = owner_tools::installed_version() else { return };
    let Ok(list) = release_notices::list_notice(&state, &installation, installed, release_now()) else { return };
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
    run_with(cli, release_discovery::fetch_releases, print_value)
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
fn release_check_installed(installed: Option<String>) -> Result<String, String> {
    installed.map_or_else(|| owner_tools::installed_version().map(str::to_owned), Ok)
}
fn run_with(
    c: Cli,
    fetch: impl FnOnce() -> Result<Value, String>,
    output: impl FnOnce(&Value, bool),
) -> Result<(), String> {
    let (value, pretty) = match c.command {
        Command::Team(team) => {
            output(&team.run()?, false);
            return Ok(());
        }
        Command::Info => {
            print!("{}", client::info(&std::env::current_exe().map_err(|e| e.to_string())?));
            return Ok(());
        }
        Command::DoorwayPin { agent_id, cwd } => {
            let (agents, _) = service::load_registry()?;
            let agent = agents
                .iter()
                .find(|a| a["id"] == agent_id.as_str())
                .ok_or_else(|| format!("unknown agent: {agent_id}"))?;
            println!("{}", doorway_pin::pin(agent, &cwd)?.0);
            return Ok(());
        }
        Command::Release {
            action: Release::Recover { transaction_id },
        } => {
            owner()?;
            (release_operations::recover(&transaction_id)?, false)
        }
        Command::Release {
            action:
                Release::Activate {
                    transaction_id,
                    installation,
                },
        } => {
            owner()?;
            if transaction_id.is_empty()
                || transaction_id.len() > 128
                || !transaction_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.~-".contains(&b))
            {
                return Err("invalid transaction ID".into());
            }
            let state = release_consent::state_dir()?;
            let mut operations = release_operations::ReleaseOperations::new(
                &state,
                &installation,
                std::time::Duration::from_secs(120),
            )?;
            match release_coordinator::activate(&mut operations, &transaction_id)? {
                release_coordinator::Outcome::Activated => (
                    json!({"transactionId":transaction_id,"phase":"activated"}),
                    false,
                ),
                release_coordinator::Outcome::RolledBack => {
                    return Err(
                        "activation failed; the prior revision was restored and admission reopened"
                            .into(),
                    )
                }
            }
        }
        Command::Release {
            action: Release::RecoverAbort { transaction_id },
        } => {
            owner()?;
            (release_abort::abort(&transaction_id)?, false)
        }
        Command::Release {
            action:
                Release::Prepare {
                    stage,
                    installation,
                    tag,
                },
        } => {
            owner()?;
            (
                release_prepare::prepare(&stage, &installation, &tag)?,
                false,
            )
        }
        Command::Release {
            action: Release::Status,
        } => {
            owner()?;
            (release_status::status()?, false)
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
                Release::RehearseDrain {
                    stage,
                    installation,
                    transaction_id,
                },
        } => {
            owner()?;
            (
                release_drain::rehearse(io::stdin().lock(), &stage, &installation, transaction_id)?,
                false,
            )
        }
        Command::Release {
            action: Release::Stage { tag, installation },
        } => {
            owner()?;
            (
                {
                    let receipt = release_stage::stage(&tag, &installation)?;
                    json!({"tag": tag, "commit": receipt["identity"]["commit"], "stage": receipt["stage"]})
                },
                false,
            )
        }
        Command::Release {
            action: Release::Approve { tag, installation },
        } => {
            owner()?;
            return release_consent::approve(&tag, &installation);
        }
        Command::Release {
            action: Release::Inspect { tag },
        } => {
            owner()?;
            (release_identity::inspect(&tag)?, false)
        }
        Command::Release {
            action: Release::VerifyInventory { stage, tag, commit },
        } => {
            owner()?;
            (
                release_inventory::verify(io::stdin().lock(), &stage, &tag, &commit)?,
                false,
            )
        }
        Command::Release {
            action: Release::ValidateManifest { tag, commit },
        } => {
            owner()?;
            (
                release_manifest::validate(io::stdin().lock(), &tag, &commit)?,
                false,
            )
        }
        Command::Release {
            action: Release::VerifyReceipt { stage },
        } => {
            owner()?;
            (release_receipt::verify(io::stdin().lock(), &stage)?, false)
        }
        Command::Release {
            action: Release::VerifyStage { stage, commit, tag },
        } => {
            owner()?;
            (
                release_stage::verify(io::stdin().lock(), &stage, &tag, &commit)?,
                false,
            )
        }
        Command::Release {
            action: Release::InspectCheckout { installation },
        } => {
            owner()?;
            (release_checkout::inspect(&installation)?, false)
        }
        Command::Release {
            action: Release::InspectNativeService,
        } => {
            owner()?;
            (release_native_service::inspect()?, false)
        }
        Command::Release {
            action: Release::CheckRunning,
        } => {
            owner()?;
            (release_running::check()?, false)
        }
        Command::Release {
            action:
                Release::Discover {
                    installed,
                    include_prereleases,
                },
        } => {
            owner()?;
            let releases = release_discovery::read_releases(io::stdin().lock())?;
            (
                release_discovery::discover(&installed, include_prereleases, &releases)?,
                false,
            )
        }
        Command::Release {
            action:
                Release::Check {
                    installed,
                    include_prereleases,
                },
        } => {
            owner()?;
            let installed = release_check_installed(installed)?;
            (
                check_release(&installed, include_prereleases, fetch)?,
                false,
            )
        }
        Command::Release {
            action: Release::Updates { installed, installation, json, check },
        } => {
            owner()?;
            let installation = resolve_installation(&installation)?;
            let installed = match installed {
                Some(version) => version,
                None => owner_tools::installed_version()?.to_string(),
            };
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
                    let list = release_notices::list_notice(&state, &installation, owner_tools::installed_version()?, now)?;
                    let first = list["pending"].as_array().and_then(|p| p.first())
                        .and_then(|n| n["identityDigest"].as_str().map(str::to_owned));
                    first.ok_or("no pending release to approve; run `release updates` first")?
                }
            };
            release_notices::require_newer(&state, &installation, &digest, owner_tools::installed_version()?)?;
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
            return service::run();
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
            // The service authenticates every request itself; it must also start
            // under a sanitized operator environment that carries relay vars.
            if let Session::Service { socket, acp_agent } = action { return session_service::run(socket, acp_agent); }
            owner()?;
            match action {
                Session::Service { socket, acp_agent } => return session_service::run(socket, acp_agent),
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
        Command::Status { json } => {
            owner()?;
            (client::request("GET", "/v1/status", None)?, !json)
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
    output(&value, pretty);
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
        assert_eq!(release_check_installed(installed).unwrap(), owner_tools::installed_version().unwrap());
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
