//! `artifactd` as a shell runs it.
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// What a run prints. It must end by itself: a server that started is stopped and fails the test.
fn run(args: &[&str]) -> Output {
    let ports = [(); 2].map(|_| TcpListener::bind("127.0.0.1:0").unwrap());
    let [port, content] = ports.map(|listener| listener.local_addr().unwrap().port().to_string());
    let dir = std::env::temp_dir().join(format!("artifactd-cli-{port}"));
    let mut child = Command::new(env!("CARGO_BIN_EXE_artifactd"))
        .args(args)
        .env("HOME", &dir)
        .env("AGENT_ARTIFACTS_DIR", &dir)
        .env("AGENT_ARTIFACTS_PORT", port)
        .env("AGENT_ARTIFACTS_CONTENT_PORT", content)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            std::fs::remove_dir_all(&dir).ok();
            panic!("artifactd {args:?} kept running");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!dir.exists(), "artifactd {args:?} started a server");
    output
}

#[test]
fn asking_a_command_for_help_runs_nothing() {
    for args in [["serve", "--help"], ["serve", "-h"], ["list", "--help"]] {
        let output = run(&args);
        assert!(output.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: artifactd"), "{args:?}");
    }
}

#[test]
fn serve_refuses_arguments_it_would_ignore() {
    let output = run(&["serve", "--port"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--port"));
}
