# Slumber 0.1.5

- Wake the original Antigravity CLI conversation after a local or SSH command finishes. Run `slumber init --agent antigravity` and start `slumber daemon start` from your project terminal before opening `agy`. The CLI can be closed while the task runs.
- Detect the submitting agent automatically, or select one with `--agent codex|antigravity` and `--session-id`. Inspect headless replies in the job’s `resume.log` and use `slumber retry <job-id>` for failed wake-ups.
- Upgrade the daemon protocol to 6. Existing job records remain readable. Finish active jobs before updating. Update clap to 4.6.10 and anyhow to 1.0.105.
- Require serde_json 1.0.157 to address RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659. Replace the yanked pin-project-lite 0.2.17 with 0.2.19.

# Slumber 0.1.4

- Request background resumption of the original Codex thread when `codex queue` supports `--resume`. Older clients use queue-only delivery. Run `slumber doctor` to check locally.
- If Codex accepts the message but warns about resuming, inspect the job’s `resume.log` and open the original thread with `codex resume <session-id>` to pick up the queued event.
- Update clap to 4.6.9 and nix to 0.32.0. Existing jobs use daemon protocol 5.

# Slumber 0.1.3

- Make `slumber status` show running jobs plus outcomes from the rolling previous 24 hours, with no default count cap. Filter completed jobs by exit time regardless of wake-up state; stopped/unknown records without an exit time use their start or submission time.
- Add `slumber history` for all saved jobs. Both views accept `--limit N` to cap completed/stopped records while keeping running jobs visible; listing never deletes historical data.
- Wait for the daemon's state lock to be released before reporting a successful stop, preventing immediate restart or update from racing shutdown cleanup.
- Update clap to 4.6.7, serde_json to 1.0.154 and tokio to 1.54.1. The daemon protocol remains version 5; no state migration is required.
- Refresh public installation instructions. Use `slumber update` to install the latest stable release after active tasks and wake-up hooks finish.

# Slumber 0.1.2

- Stop monitoring with an explicit unknown outcome when a successful SSH probe confirms the recorded process is gone and no exit record exists. Keep monitoring during connection failures; check the exit file again after probing to avoid a completion race.
- Always show unresolved jobs regardless of the completed-history limit, and persist recovery errors for missing request files.
- Add `slumber update` using the embedded installer, with latest/selected releases, offline installation and authenticated GitHub downloads. Preserve active-job protection, atomic replacement and the original binary on pre-install failure.

# Slumber 0.1.1

Initial distribution of the local/one-SSH-server MVP, including the fixes below. The repository remains private; download assets with an authorized GitHub account. See RELEASING.md for verification and rollback.

- Verify terminal independence with a real submitting PTY and tmux server teardown, and test remote-wrapper survival after launcher exit and SIGHUP. Document Slumber-owned detachment and the limits of terminal, reboot and failure guarantees.
- Clarify the agent contract: launch new tasks through Slumber, use native SSH mode, and monitor existing tasks only through run-specific completion records. Re-running init upgrades the exact original generated contract without replacing customized instructions.
- Restore tmux auto-splitting when an agent preserves `TMUX` but strips `TMUX_PANE`, targeting that session rather than a different client's session. Surface pane failures to the submitting CLI.
- Explain unavailable draft assets and stable/prerelease download URLs in installer errors; cover piped installation and unavailable downloads.
- Expand CLI help with execution, log, environment and wake-up contracts. Clarify application buffering and foreground/background task requirements.
- Extend real tmux checks to missing pane variables and a competing session; verify 100,000 lines on each log stream plus trailing bytes without newlines.
- Update nix and GitHub Actions dependencies, and synchronize the wake-up retry test with task completion instead of a fixed task duration.

# Slumber 0.1.0 — release candidate

Earlier development candidate; superseded by 0.1.1.

- Hand off shell commands to a private local daemon, capture separate stdout/stderr logs, and deliver completion metadata to Codex through `codex queue` or a custom shell hook.
- Execute on one SSH server without a remote agent installation; recover remote monitoring after a local daemon restart.
- Display both logs in an adaptive detached tmux pane and close it before wake-up.
- Add explicit init selection, standalone `--no-resume`, doctor, daemon start/status/stop and failed-wake-up retry.
- Authenticate IPC peers, validate private directories, write private state atomically, isolate job environments, and clear credentials after successful wake-up.
- Add user-local installation/uninstallation, clean-environment smoke tests, four-platform CI, dependency/secret scanning and a manually invoked draft-release workflow.

Protocol version 5 requires restarting earlier MVP daemons after their jobs finish. Full environment snapshots are temporarily persisted for local and remote jobs; failed wake-ups retain them for retry. Read SECURITY.md before using credential-bearing environments.
