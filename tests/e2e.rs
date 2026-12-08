use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn temp_root(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("slumber-{name}-{}-{nonce}", std::process::id()))
}

fn isolated(command: &mut Command, root: &Path) {
    fs::create_dir_all(root).unwrap();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    command
        .env("SLUMBER_HOME", root.join("state"))
        .env("SLUMBER_SOCKET", root.join("slumber.sock"))
        .env_remove("CODEX_THREAD_ID")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID")
        .env_remove("CODEX_SESSION_ID")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
}

#[test]
fn status_is_recent_and_history_is_complete_without_starting_daemon() {
    let root = temp_root("views");
    let query = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_slumber"));
        isolated(&mut command, &root);
        let output = command.args(args).output().unwrap();
        assert!(output.status.success(), "{:?}", output);
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(query(&["status"]).contains("slumber history"));
    assert!(query(&["history"]).contains("No jobs"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut saved = Vec::new();
    for index in 0..10 {
        let id = format!("fixture-{index}");
        let job_dir = root.join("state/jobs").join(&id);
        fs::create_dir_all(&job_dir).unwrap();
        let mut meta = serde_json::json!({
            "job_id": id, "command": "true", "cwd": "/tmp",
            "created_at": now - 100_000 + index,
            "started_at": now - 100_000 + index,
            "finished_at": now - 60, "pgid": null,
            "exit_status": {"Exited": 0}, "resumed_at": now - 30,
        });
        match index {
            0 => {
                // Running, despite an old submission.
                meta["exit_status"] = serde_json::Value::Null;
                meta["finished_at"] = serde_json::Value::Null;
                meta["resumed_at"] = serde_json::Value::Null;
            }
            1 => {
                // Old task exit, even though wake-up was recent.
                meta["finished_at"] = (now - 90_000).into();
            }
            2 => {
                // Old stopped monitor, unknown task outcome.
                meta["exit_status"] = serde_json::Value::Null;
                meta["finished_at"] = serde_json::Value::Null;
                meta["resumed_at"] = serde_json::Value::Null;
                meta["resume_error"] = "outcome unknown".into();
            }
            3 => {
                // Recent failure with pending wake-up.
                meta["exit_status"] = serde_json::json!({"Exited": 7});
                meta["resumed_at"] = serde_json::Value::Null;
            }
            _ => {}
        }
        let path = job_dir.join("meta.json");
        let contents = serde_json::to_vec(&meta).unwrap();
        fs::write(&path, &contents).unwrap();
        saved.push((path, contents));
    }
    let status = query(&["status"]);
    let history = query(&["history"]);
    let running = query(&["status", "--limit", "0"]);
    let limited = query(&["history", "--limit", "1"]);
    for index in 0..10 {
        let id = format!("fixture-{index}");
        assert_eq!(status.contains(&id), index != 1 && index != 2);
        assert!(history.contains(&id));
        assert_eq!(running.contains(&id), index == 0);
        assert_eq!(limited.contains(&id), index == 0 || index == 9);
    }
    assert!(status.contains("wake-up: pending"));
    assert!(history.contains("monitoring: STOPPED"));
    assert!(!root.join("slumber.sock").exists());
    assert!(!root.join("state/slumberd.pid").exists());
    for (path, contents) in saved {
        assert_eq!(fs::read(path).unwrap(), contents);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn daemon_stop_waits_for_shutdown_lock_release() {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
    };

    let root = temp_root("stop");
    let mut command = Command::new(env!("CARGO_BIN_EXE_slumber"));
    isolated(&mut command, &root);
    fs::create_dir_all(root.join("state")).unwrap();
    let lock = fs::File::create(root.join("state/daemon.lock")).unwrap();
    lock.lock().unwrap();
    let socket = root.join("slumber.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let mut child = command
        .args(["daemon", "stop"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The CLI first probes the socket, then connects again to send Stop.
    drop(listener.accept().unwrap());
    let (mut stream, _) = listener.accept().unwrap();
    let mut request = String::new();
    BufReader::new(&stream).read_line(&mut request).unwrap();
    assert!(request.contains("Stop"));
    stream
        .write_all(b"{\"message\":\"Daemon stopped.\"}\n")
        .unwrap();
    fs::remove_file(socket).unwrap();
    drop(listener);
    // Simulate the shutdown interval after unlinking the socket but before
    // releasing the lock. The caller must not report success in this interval.
    thread::sleep(Duration::from_millis(150));
    let exited_before_unlock = child.try_wait().unwrap().is_some();
    drop(lock);
    let output = child.wait_with_output().unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(
        !exited_before_unlock,
        "stop returned before shutdown completed"
    );
    assert!(output.status.success(), "{:?}", output);
}

#[test]
fn delegates_records_and_resumes_a_job() {
    let binary = env!("CARGO_BIN_EXE_slumber");
    let root = temp_root("e2e");
    fs::create_dir_all(&root).unwrap();
    let child_pid_path = root.join("child.pid");
    let delegated = format!(
        "sleep 30 & echo $! > '{}'; printf \"$LOG_BODY\"; printf \"$ERR_BODY\" >&2; exit 7",
        child_pid_path.display()
    );

    let mut run = Command::new(binary);
    isolated(&mut run, &root);
    let output = run
        .env("LOG_BODY", "output-only-body")
        .env("ERR_BODY", "error-only-body")
        .args([
            "run",
            "--resume-template",
            "printf resumed > \"$SLUMBER_HOME/resumed\"",
        ])
        .arg(delegated)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let submission = String::from_utf8(output.stdout).unwrap();
    let job_id = submission.split_whitespace().nth(1).unwrap();
    let job_dir = root.join("state/jobs").join(job_id);

    for _ in 0..50 {
        if job_dir.join("payload.md").exists() && root.join("state/resumed").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    let meta = fs::read_to_string(job_dir.join("meta.json")).unwrap();
    let stdout = fs::read_to_string(job_dir.join("stdout.log")).unwrap();
    let stderr = fs::read_to_string(job_dir.join("stderr.log")).unwrap();
    let payload = fs::read_to_string(job_dir.join("payload.md")).unwrap();
    let child_pid: i32 = fs::read_to_string(&child_pid_path)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut child_was_cleaned_up = false;
    for _ in 0..50 {
        if nix::sys::signal::kill(nix::unistd::Pid::from_raw(child_pid), None)
            == Err(nix::errno::Errno::ESRCH)
        {
            child_was_cleaned_up = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    let mut status = Command::new(binary);
    isolated(&mut status, &root);
    let status = status.arg("status").output().unwrap();

    let daemon_pid: i32 = fs::read_to_string(root.join("state/slumberd.pid"))
        .unwrap()
        .parse()
        .unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(daemon_pid),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    thread::sleep(Duration::from_millis(20));
    fs::remove_dir_all(&root).unwrap();

    assert!(meta.contains("\"Exited\": 7"));
    assert_eq!(stdout, "output-only-body");
    assert_eq!(stderr, "error-only-body");
    assert!(payload.contains("Exit Status      : exit 7"));
    assert!(!payload.contains("output-only-body"));
    assert!(!payload.contains("error-only-body"));
    assert!(child_was_cleaned_up, "background process was left running");
    assert!(String::from_utf8(status.stdout).unwrap().contains("exit 7"));
}

#[test]
fn antigravity_retries_in_the_original_conversation_after_restart() {
    let root = temp_root("agy");
    let client = root.join("agy");
    let mut mixed = Command::new(env!("CARGO_BIN_EXE_slumber"));
    isolated(&mut mixed, &root);
    let rejected = mixed
        .env("CODEX_THREAD_ID", "codex-thread")
        .env("ANTIGRAVITY_CONVERSATION_ID", "saved-thread")
        .args(["run", "exit 0"])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("both agent sessions"));
    let call = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_slumber"));
        isolated(&mut command, &root);
        command
            .current_dir(&root)
            .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("ANTIGRAVITY_CONVERSATION_ID", "saved-thread")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(call(&["init", "--agent", "antigravity"]).status.success());
    assert!(
        fs::read_to_string(root.join("AGENTS.md"))
            .unwrap()
            .contains("SLUMBER PROTOCOL")
    );
    fs::write(&client, r#"#!/bin/sh
set -eu
[ "$#" = 4 ] && [ "$1" = "--conversation=saved-thread" ] && [ "$2" = "--disable-slash-commands" ] && [ "$3" = "--print" ] || exit 2
[ "$4" = "$(cat "$SLUMBER_PAYLOAD_PATH")" ]
[ "$SLUMBER_SESSION_ID" = saved-thread ]
[ -f allow-wake ]
echo acknowledged
"#).unwrap();
    fs::set_permissions(&client, fs::Permissions::from_mode(0o700)).unwrap();
    let run = call(&["run", "echo run >> count; exit 7"]);
    assert!(run.status.success(), "{run:?}");
    let out = String::from_utf8(run.stdout).unwrap();
    let id = out.split_whitespace().nth(1).unwrap();
    let job = root.join("state/jobs").join(id);
    let wait = |file: &str, needle: &str| {
        for _ in 0..250 {
            if fs::read_to_string(job.join(file))
                .unwrap_or_default()
                .contains(needle)
            {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("missing {needle} in {file}");
    };
    wait("meta.json", "wake-up command failed");
    assert!(
        String::from_utf8(call(&["status"]).stdout)
            .unwrap()
            .contains("exit 7")
    );
    assert!(call(&["daemon", "stop"]).status.success());
    fs::write(root.join("allow-wake"), "").unwrap();
    assert!(call(&["retry", id]).status.success());
    wait("request.json", "\"env_vars\": {}");
    assert!(
        fs::read_to_string(job.join("resume.log"))
            .unwrap()
            .contains("acknowledged")
    );
    assert_eq!(fs::read_to_string(root.join("count")).unwrap(), "run\n");
    assert!(call(&["daemon", "stop"]).status.success());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn init_is_idempotent() {
    let binary = env!("CARGO_BIN_EXE_slumber");
    let root = temp_root("init");
    fs::create_dir_all(&root).unwrap();
    let instructions = root.join("AGENTS.md");
    fs::write(&instructions, "# Existing instructions\n").unwrap();

    for _ in 0..2 {
        let output = Command::new(binary)
            .args(["init", "--file"])
            .arg(&instructions)
            .output()
            .unwrap();
        assert!(output.status.success());
    }

    let content = fs::read_to_string(&instructions).unwrap();
    assert!(content.contains("submit the actual foreground command"));
    assert!(content.contains("slumber run --ssh <host>"));
    assert!(content.contains("run-specific completion record"));
    let contract = content.split_once("<!-- SLUMBER PROTOCOL -->").unwrap().1;
    assert!(include_str!("../README.md").contains(contract.trim()));

    let legacy = "# Existing instructions\n\n<!-- SLUMBER PROTOCOL -->\nYou have a background delegator: `slumber run \"<command>\"`.\nRULE:\n- If you need immediate output to write your next command -> run it directly.\n- If your current work is done and you are ready to hand off execution and stop working until it finishes -> use `slumber run \"<command>\"` and exit.\n\n## Project rules\nKeep these rules.\n";
    fs::write(&instructions, legacy).unwrap();
    for _ in 0..2 {
        let output = Command::new(binary)
            .args(["init", "--file"])
            .arg(&instructions)
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    assert_eq!(
        fs::read_to_string(&instructions).unwrap(),
        format!("{content}\n## Project rules\nKeep these rules.\n")
    );

    let customized =
        "# Existing instructions\n<!-- SLUMBER PROTOCOL -->\nMy custom handoff rules.\n";
    fs::write(&instructions, customized).unwrap();
    let output = Command::new(binary)
        .args(["init", "--file"])
        .arg(&instructions)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("left unchanged")
    );
    assert_eq!(fs::read_to_string(&instructions).unwrap(), customized);
    let no_choice = Command::new(binary)
        .current_dir(&root)
        .arg("init")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!no_choice.status.success());
    assert!(!root.join("CLAUDE.md").exists());
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(content.matches("<!-- SLUMBER PROTOCOL -->").count(), 1);
}

#[test]
fn codex_queues_once_using_the_submitting_clients_resume_capability() {
    let root = temp_root("queue");
    let binary = env!("CARGO_BIN_EXE_slumber");
    let run = |args: &[&str], path: &str| {
        let mut command = Command::new(binary);
        command.env_clear().env("PATH", path);
        isolated(&mut command, &root);
        let output = command.args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    // Start the daemon without codex on its PATH. Each request supplies its own client.
    run(&["daemon", "start"], "/usr/bin:/bin");
    for (client, option) in [("modern", "--resume"), ("legacy", "--resume-other")] {
        let bin = root.join(client);
        fs::create_dir(&bin).unwrap();
        let codex = bin.join("codex");
        fs::write(
            &codex,
            format!(
                r#"#!/bin/sh
set -eu
[ "$1" = queue ]
shift
if [ "$1" = --help ]; then echo '  {option}  example option'; exit 0; fi
echo attempt >> "$SLUMBER_HOME/{client}-attempts"
if [ '{client}' = modern ]; then [ "$1" = --resume ]; shift; fi
[ "$#" -eq 4 ] && [ "$1" = --thread ] && [ "$2" = sample ] && [ "$3" = --message ] || exit 7
[ "$4" = "$(cat "$SLUMBER_PAYLOAD_PATH")" ]
echo 'queued message' >&2
if [ '{client}' = modern ]; then echo 'warning: resume failed' >&2; fi
"#
            ),
        )
        .unwrap();
        fs::set_permissions(codex, fs::Permissions::from_mode(0o700)).unwrap();
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let accepted = run(&["run", "--session-id", "sample", "true"], &path);
        let id = accepted.split_whitespace().nth(1).unwrap();
        let job = root.join("state/jobs").join(id);
        let completed = (0..250).any(|_| {
            let meta: serde_json::Value =
                serde_json::from_slice(&fs::read(job.join("meta.json")).unwrap()).unwrap();
            if meta["resumed_at"].is_number() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
            false
        });
        let log = fs::read_to_string(job.join("resume.log")).unwrap();
        assert!(completed && log.contains("queued message"), "{log}");
        assert_eq!(log.contains("warning: resume failed"), client == "modern");
        assert_eq!(
            fs::read_to_string(root.join(format!("state/{client}-attempts"))).unwrap(),
            "attempt\n"
        );
    }
    run(&["daemon", "stop"], "/usr/bin:/bin");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_wakeup_is_visible_retryable_and_blocks_stop_while_active() {
    let binary = env!("CARGO_BIN_EXE_slumber");
    let root = temp_root("retry");
    let mut run = Command::new(binary);
    isolated(&mut run, &root);
    let output = run.env("REQUEST_SECRET", "snapshot-secret")
        .args(["run", "--resume-template", "test -f \"$SLUMBER_HOME/allow-resume\" || { echo retry-needed >&2; exit 12; }; printf '%s' \"$REQUEST_SECRET\" > \"$SLUMBER_HOME/retried\"", "attempt=0; while [ ! -f \"$SLUMBER_HOME/allow-task\" ] && [ \"$attempt\" -lt 200 ]; do sleep 0.05; attempt=$((attempt + 1)); done"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let submission = String::from_utf8(output.stdout).unwrap();
    let id = submission.split_whitespace().nth(1).unwrap();
    let dir = root.join("state/jobs").join(id);
    let mut stop = Command::new(binary);
    isolated(&mut stop, &root);
    assert!(
        !stop
            .args(["daemon", "stop"])
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::write(root.join("state/allow-task"), "").unwrap();
    for _ in 0..500 {
        if fs::read_to_string(dir.join("meta.json"))
            .unwrap()
            .contains("wake-up command failed")
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let meta = fs::read_to_string(dir.join("meta.json")).unwrap();
    assert!(meta.contains("wake-up command failed"), "{meta}");
    assert!(meta.contains("\"resumed_at\": null"));
    assert!(
        fs::read_to_string(dir.join("resume.log"))
            .unwrap()
            .contains("retry-needed")
    );
    fs::write(root.join("state/allow-resume"), "").unwrap();
    let mut retry = Command::new(binary);
    isolated(&mut retry, &root);
    assert!(retry.args(["retry", id]).output().unwrap().status.success());
    for _ in 0..100 {
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("request.json")).unwrap()).unwrap();
        if value["env_vars"].as_object().unwrap().is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        fs::read_to_string(root.join("state/retried")).unwrap(),
        "snapshot-secret"
    );
    assert!(
        !fs::read_to_string(dir.join("request.json"))
            .unwrap()
            .contains("snapshot-secret")
    );
    let mut stop = Command::new(binary);
    isolated(&mut stop, &root);
    assert!(
        stop.args(["daemon", "stop"])
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn refuses_shared_socket_directory_without_changing_permissions() {
    let binary = env!("CARGO_BIN_EXE_slumber");
    let root = temp_root("permissions");
    let mut command = Command::new(binary);
    isolated(&mut command, &root);
    let shared = root.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
    let output = command
        .env("SLUMBER_SOCKET", shared.join("socket"))
        .args(["run", "--no-resume", "true"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("0700"));
    assert_eq!(
        fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
        0o777
    );
    assert!(!shared.join("socket").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn remote_job_recovers_after_local_daemon_restart() {
    let binary = env!("CARGO_BIN_EXE_slumber");
    let root = temp_root("remote");
    let fake_bin = root.join("bin");
    let fake_remote = root.join("remote");
    let tmux_state = root.join("tmux");
    fs::create_dir_all(&fake_bin).unwrap();
    fs::create_dir_all(&fake_remote).unwrap();
    fs::create_dir_all(&tmux_state).unwrap();
    let fake_ssh = fake_bin.join("ssh");
    fs::write(
        &fake_ssh,
        r#"#!/bin/sh
case "$*" in
  *"sh -s"*)
    cat > "$FAKE_SSH_HOME/wrapper.sh"
    printf '4242\n'
    ;;
  *"exit_code"*)
    test -f "$FAKE_SSH_HOME/exit_code" || exit 1
    cat "$FAKE_SSH_HOME/exit_code"
    ;;
  *"stdout.log"*) printf 'remote stdout' ;;
  *"stderr.log"*) printf 'remote stderr' ;;
  *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let fake_tmux = fake_bin.join("tmux");
    fs::write(
        &fake_tmux,
        r#"#!/bin/sh
case "$1" in
  display-message) printf '20 40 %%2\n' ;;
  split-window)
    printf '%s\n' "$*" > "$TMUX_TEST_DIR/split"
    printf '%%9\n'
    ;;
  kill-pane)
    printf '%s\n' "$*" > "$TMUX_TEST_DIR/killed"
    ;;
  *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&fake_tmux, fs::Permissions::from_mode(0o700)).unwrap();
    let fake_path = format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap());

    let configure = |command: &mut Command| {
        isolated(command, &root);
        command
            .env("PATH", &fake_path)
            .env("FAKE_SSH_HOME", &fake_remote)
            .env("TMUX", "/tmp/fake-remote-tmux,456,0")
            .env("TMUX_PANE", "%2")
            .env("TMUX_TEST_DIR", &tmux_state);
    };

    let mut run = Command::new(binary);
    configure(&mut run);
    run.env("REMOTE_TEST_SECRET", "request-secret")
        .env_remove("DAEMON_ONLY_SECRET");
    let output = run
        .args([
            "run",
            "--ssh",
            "gpu-box",
            "--resume-template",
            "test -f \"$TMUX_TEST_DIR/killed\" && printf '%s|%s' \"$REMOTE_TEST_SECRET\" \"${DAEMON_ONLY_SECRET-unset}\" > \"$SLUMBER_HOME/resumed\"",
            "printf remote-command",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let submission = String::from_utf8(output.stdout).unwrap();
    let job_id = submission.split_whitespace().nth(1).unwrap().to_owned();
    let local_job = root.join("state/jobs").join(&job_id);
    let persisted_request = fs::read_to_string(local_job.join("request.json")).unwrap();
    let request_mode = fs::metadata(local_job.join("request.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let job_dir_mode = fs::metadata(&local_job).unwrap().permissions().mode() & 0o777;
    let first_daemon: i32 = fs::read_to_string(root.join("state/slumberd.pid"))
        .unwrap()
        .parse()
        .unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(first_daemon),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    thread::sleep(Duration::from_millis(50));

    fs::write(fake_remote.join("exit_code"), "23\n").unwrap();
    let mut daemon_command = Command::new(binary);
    configure(&mut daemon_command);
    daemon_command
        .env_remove("REMOTE_TEST_SECRET")
        .env("DAEMON_ONLY_SECRET", "daemon-secret");
    let mut daemon = daemon_command
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    for _ in 0..100 {
        let request_is_cleared = fs::read_to_string(local_job.join("request.json"))
            .map(|request| !request.contains("request-secret"))
            .unwrap_or(false);
        if root.join("state/resumed").exists()
            && local_job.join("payload.md").exists()
            && request_is_cleared
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    let meta = fs::read_to_string(local_job.join("meta.json")).unwrap();
    let request = fs::read_to_string(local_job.join("request.json")).unwrap();
    let payload = fs::read_to_string(local_job.join("payload.md")).unwrap();
    let wrapper = fs::read_to_string(fake_remote.join("wrapper.sh")).unwrap();
    let tmux_split = fs::read_to_string(tmux_state.join("split")).unwrap();
    let tmux_kill = fs::read_to_string(tmux_state.join("killed")).unwrap();
    let resumed = fs::read_to_string(root.join("state/resumed")).unwrap();
    let mut logs = Command::new(binary);
    configure(&mut logs);
    let logs = logs.args(["logs", &job_id]).output().unwrap();

    daemon.kill().unwrap();
    daemon.wait().unwrap();
    fs::remove_dir_all(&root).unwrap();

    assert!(meta.contains("\"Exited\": 23"));
    assert!(meta.contains("\"ssh_target\": \"gpu-box\""));
    assert!(persisted_request.contains("request-secret"));
    assert_eq!(request_mode, 0o600);
    assert_eq!(job_dir_mode, 0o700);
    assert!(!request.contains("request-secret"));
    assert!(request.contains("\"env_vars\": {}"));
    assert_eq!(resumed, "request-secret|unset");
    assert!(payload.contains("Remote Target    : gpu-box"));
    assert!(payload.contains("gpu-box:~/.slumber/jobs/"));
    assert!(tmux_split.contains("ssh -t"));
    assert!(tmux_split.contains("split-window -v"));
    assert!(tmux_split.contains("gpu-box"));
    assert!(tmux_split.contains("stdout.log"));
    assert!(tmux_split.contains("stderr.log"));
    assert!(tmux_kill.contains("kill-pane -t %9"));
    assert!(wrapper.contains("nohup sh -c"));
    assert!(wrapper.contains("exit_code.tmp"));
    assert_eq!(String::from_utf8(logs.stdout).unwrap(), "remote stdout");
}

#[test]
fn tmux_log_pane_opens_and_closes_before_resume() {
    let binary = env!("CARGO_BIN_EXE_slumber");
    let root = temp_root("tmux");
    let fake_bin = root.join("bin");
    let tmux_state = root.join("tmux");
    fs::create_dir_all(&fake_bin).unwrap();
    fs::create_dir_all(&tmux_state).unwrap();
    let fake_tmux = fake_bin.join("tmux");
    fs::write(
        &fake_tmux,
        r#"#!/bin/sh
case "$1" in
  display-message)
    if [ "${FAIL_TMUX-}" = 1 ]; then echo 'pane unavailable' >&2; exit 1; fi
    printf '80 24 %%1\n' ;;
  split-window)
    printf 'split %s\n' "$*" >> "$TMUX_TEST_DIR/events"
    printf '%%7\n'
    ;;
  kill-pane)
    printf 'kill %s\n' "$*" >> "$TMUX_TEST_DIR/events"
    : > "$TMUX_TEST_DIR/killed"
    exit 1 # Simulate an already-closed pane: wake-up must still happen.
    ;;
  *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&fake_tmux, fs::Permissions::from_mode(0o700)).unwrap();
    let fake_path = format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap());
    let configure = |command: &mut Command| {
        isolated(command, &root);
        command
            .env("PATH", &fake_path)
            .env("TMUX", "/tmp/fake-tmux,123,0")
            .env("TMUX_PANE", "%1")
            .env("TMUX_TEST_DIR", &tmux_state);
    };

    let mut run = Command::new(binary);
    configure(&mut run);
    let output = run
        .args([
            "run",
            "--resume-template",
            "test -f \"$TMUX_TEST_DIR/killed\" && printf resumed > \"$SLUMBER_HOME/resumed\"",
            "sleep 0.05",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let submission = String::from_utf8(output.stdout).unwrap();
    assert!(submission.contains("tail pane: %7"));
    let job_id = submission.split_whitespace().nth(1).unwrap();
    let job_dir = root.join("state/jobs").join(job_id);
    for _ in 0..50 {
        if root.join("state/resumed").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let meta = fs::read_to_string(job_dir.join("meta.json")).unwrap();
    let first_events = fs::read_to_string(tmux_state.join("events")).unwrap();

    let mut no_tail = Command::new(binary);
    configure(&mut no_tail);
    let output = no_tail
        .args(["run", "--no-tail", "--resume-template", "true", "true"])
        .output()
        .unwrap();
    assert!(output.status.success());
    thread::sleep(Duration::from_millis(50));

    fs::write(root.join("state/config.toml"), "auto_tmux_tail = false\n").unwrap();
    let mut config_disabled = Command::new(binary);
    configure(&mut config_disabled);
    let output = config_disabled
        .args(["run", "--resume-template", "true", "true"])
        .output()
        .unwrap();
    assert!(output.status.success());
    thread::sleep(Duration::from_millis(50));
    let final_events = fs::read_to_string(tmux_state.join("events")).unwrap();

    fs::remove_file(root.join("state/config.toml")).unwrap();
    let mut failed_pane = Command::new(binary);
    configure(&mut failed_pane);
    let output = failed_pane
        .env("FAIL_TMUX", "1")
        .args(["run", "--no-resume", "true"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "pane failure must not reject a submitted task"
    );
    let warning = String::from_utf8(output.stderr).unwrap();
    assert!(warning.contains("pane unavailable"));
    assert!(warning.contains("Task submission succeeded"));
    thread::sleep(Duration::from_millis(50));

    let daemon_pid: i32 = fs::read_to_string(root.join("state/slumberd.pid"))
        .unwrap()
        .parse()
        .unwrap();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(daemon_pid),
        nix::sys::signal::Signal::SIGTERM,
    )
    .unwrap();
    thread::sleep(Duration::from_millis(20));
    fs::remove_dir_all(&root).unwrap();

    assert!(meta.contains("\"tmux_pane_id\": \"%7\""));
    assert!(first_events.contains("split split-window -h -d -P -F #{pane_id} -t %1"));
    assert!(first_events.contains("tail -f -n 20"));
    assert!(first_events.contains("stdout.log"));
    assert!(first_events.contains("stderr.log"));
    assert!(first_events.contains("kill kill-pane -t %7"));
    assert_eq!(first_events, final_events);
}

#[test]
fn piped_installer_downloads_and_explains_unpublished_assets() {
    let binary = env!("CARGO_BIN_EXE_slumber");
    let root = temp_root("inst");
    let fake_bin = root.join("fake-bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let curl = fake_bin.join("curl");
    fs::write(
        &curl,
        r#"#!/bin/sh
set -eu
destination=
url=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) destination=$2; shift 2 ;;
    https://*) url=$1; shift ;;
    *) shift ;;
  esac
done
case "$url" in
  "https://github.com/phoenys/slumber/releases/$EXPECTED_RELEASE_PATH/slumber-"*) ;;
  *) echo 'unexpected download URL' >&2; exit 1 ;;
esac
if [ "${MISSING_ASSET-}" = 1 ]; then printf 404; exit 22; fi
cp "$TEST_BINARY" "$destination"
printf 200
"#,
    )
    .unwrap();
    fs::set_permissions(curl, fs::Permissions::from_mode(0o700)).unwrap();
    // Linux runners have gh in /usr/bin: never let the 404 fixture fall back
    // to the real network or the runner's authentication configuration.
    let gh = fake_bin.join("gh");
    fs::write(&gh, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(gh, fs::Permissions::from_mode(0o700)).unwrap();
    let installer = Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let configure = |command: &mut Command| {
        isolated(command, &root);
        command
            .env("PATH", format!("{}:/usr/bin:/bin", fake_bin.display()))
            .env("TEST_BINARY", binary)
            .env("SLUMBER_INSTALL_DIR", root.join("installed"))
            .env_remove("SLUMBER_VERSION")
            .stdin(fs::File::open(&installer).unwrap());
    };
    for (version, path) in [
        (None, "latest/download"),
        (Some("v0.1.0-rc.1"), "download/v0.1.0-rc.1"),
    ] {
        let mut install = Command::new("sh");
        configure(&mut install);
        install
            .env("EXPECTED_RELEASE_PATH", path)
            .arg("-s")
            .arg("--");
        if let Some(version) = version {
            install.args(["--version", version]);
        }
        let output = install.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut missing = Command::new("sh");
    configure(&mut missing);
    let output = missing
        .env("EXPECTED_RELEASE_PATH", "latest/download")
        .env("MISSING_ASSET", "1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("trying authenticated GitHub CLI"));
    assert!(error.contains("GitHub download failed"));
    assert!(error.contains("GH_CONFIG_DIR"));
    assert!(
        Command::new(root.join("installed/slumber"))
            .arg("--version")
            .status()
            .unwrap()
            .success()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn missing_remote_exit_record_stops_monitoring_but_network_errors_do_not() {
    let binary = env!("CARGO_BIN_EXE_slumber");
    let root = temp_root("lost");
    let fake_bin = root.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let ssh = fake_bin.join("ssh");
    fs::write(
        &ssh,
        r#"#!/bin/sh
case "$*" in
  *"sh -s"*) cat >/dev/null; printf '4242\n' ;;
  *) touch "$SLUMBER_HOME/probed"
     test -f "$SLUMBER_HOME/connected" || exit 255
     printf 'missing\n' ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    let configure = |command: &mut Command| {
        isolated(command, &root);
        command.env("PATH", format!("{}:/usr/bin:/bin", fake_bin.display()));
    };
    let mut run = Command::new(binary);
    configure(&mut run);
    let output = run
        .args([
            "run",
            "--ssh",
            "test-host",
            "--no-tail",
            "--no-resume",
            "true",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let submission = String::from_utf8(output.stdout).unwrap();
    let id = submission.split_whitespace().nth(1).unwrap();
    let meta_path = root.join("state/jobs").join(id).join("meta.json");
    for _ in 0..100 {
        if root.join("state/probed").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(root.join("state/probed").exists());
    let mut stop = Command::new(binary);
    configure(&mut stop);
    assert!(
        !stop
            .args(["daemon", "stop"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let meta: serde_json::Value = serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    assert!(meta["resume_error"].is_null());
    fs::write(root.join("state/connected"), "").unwrap();
    for _ in 0..500 {
        if fs::read_to_string(&meta_path)
            .unwrap()
            .contains("outcome is unknown")
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let meta: serde_json::Value = serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    assert!(
        meta["resume_error"]
            .as_str()
            .unwrap()
            .contains("outcome is unknown")
    );
    assert!(meta["exit_status"].is_null());
    assert!(meta["resumed_at"].is_null());
    let mut status = Command::new(binary);
    configure(&mut status);
    let output = status.arg("status").output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains(id) && text.contains("monitoring: STOPPED"));
    let mut stop = Command::new(binary);
    configure(&mut stop);
    assert!(
        stop.args(["daemon", "stop"])
            .output()
            .unwrap()
            .status
            .success()
    );
    // An unrecoverable historical record is persisted as an error, not hidden.
    fs::remove_file(root.join("state/jobs").join(id).join("request.json")).unwrap();
    let mut meta = meta;
    meta["resume_error"] = serde_json::Value::Null;
    fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
    let mut start = Command::new(binary);
    configure(&mut start);
    assert!(
        start
            .args(["daemon", "start"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        fs::read_to_string(&meta_path)
            .unwrap()
            .contains("cannot recover job")
    );
    let mut stop = Command::new(binary);
    configure(&mut stop);
    assert!(
        stop.args(["daemon", "stop"])
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn self_update_preserves_active_jobs_and_supports_authenticated_downloads() {
    let binary = env!("CARGO_BIN_EXE_slumber");
    let root = temp_root("update");
    let installed = root.join("installed/slumber");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    fs::copy(binary, &installed).unwrap();
    let fake_bin = root.join("bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let gh = fake_bin.join("gh");
    fs::write(
        &gh,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" > "$SLUMBER_HOME/download-args"
test "${FAIL_DOWNLOAD-}" != 1 || exit 1
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dir) destination=$2; shift 2 ;;
    --pattern) asset=$2; shift 2 ;;
    *) shift ;;
  esac
done
cp "$TEST_BINARY" "$destination/$asset"
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    let configure = |command: &mut Command| {
        isolated(command, &root);
        command
            .env("PATH", format!("{}:/usr/bin:/bin", fake_bin.display()))
            .env("TEST_BINARY", binary)
            .env("SLUMBER_INSTALL_DIR", root.join("must-not-use"));
    };
    let mut run = Command::new(&installed);
    configure(&mut run);
    assert!(run.args(["run", "--no-resume", "--no-tail", "attempt=0; while [ ! -f \"$SLUMBER_HOME/finish\" ] && [ \"$attempt\" -lt 200 ]; do sleep 0.05; attempt=$((attempt + 1)); done"]).output().unwrap().status.success());
    let mut blocked = Command::new(&installed);
    configure(&mut blocked);
    let output = blocked.args(["update", "--from", binary]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("still active"));
    fs::write(root.join("state/finish"), "").unwrap();
    for _ in 0..100 {
        let mut stop = Command::new(&installed);
        configure(&mut stop);
        if stop
            .args(["daemon", "stop"])
            .output()
            .unwrap()
            .status
            .success()
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let bad = root.join("bad-binary");
    fs::write(&bad, "#!/bin/sh\necho not-slumber\n").unwrap();
    let mut invalid = Command::new(&installed);
    configure(&mut invalid);
    assert!(
        !invalid
            .arg("update")
            .arg("--from")
            .arg(&bad)
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut failed = Command::new(&installed);
    configure(&mut failed);
    assert!(
        !failed
            .env("FAIL_DOWNLOAD", "1")
            .args(["update", "--github"])
            .output()
            .unwrap()
            .status
            .success()
    );
    for tag in [None, Some("v0.1.1")] {
        let mut update = Command::new(&installed);
        configure(&mut update);
        update.args(["update", "--github"]);
        if let Some(tag) = tag {
            update.args(["--version", tag]);
        }
        let output = update.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let args = fs::read_to_string(root.join("state/download-args")).unwrap();
        assert!(args.contains("--repo phoenys/slumber"));
        assert_eq!(args.contains("v0.1.1"), tag.is_some());
    }
    assert!(!root.join("must-not-use").exists());
    let curl = fake_bin.join("curl");
    fs::write(&curl, "#!/bin/sh\nprintf 404\nexit 22\n").unwrap();
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o700)).unwrap();
    let mut fallback = Command::new(&installed);
    configure(&mut fallback);
    let output = fallback.arg("update").output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("trying authenticated GitHub CLI"));
    assert!(
        Command::new(&installed)
            .arg("--version")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        fs::read_dir(installed.parent().unwrap()).unwrap().count(),
        1
    );
    fs::remove_dir_all(root).unwrap();
}
