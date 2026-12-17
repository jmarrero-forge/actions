//! Exercise the real launcher and holder, with substitute children for failed
//! startup. Requires Linux /proc and Python 3, but no root, credentials or network.
#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use runner_labels::probe::{holder, start_read};

const LIMIT: Duration = Duration::from_secs(5);

// Run the launcher in a separate process so even a stuck readiness wait is
// bounded by the test. Keep it alive while the parent inspects its child.
#[test]
#[ignore = "subprocess entry point"]
fn launcher() {
    let command = if let Ok(code) = std::env::var("CHILD_CODE") {
        let mut cmd = Command::new("/usr/bin/setsid");
        cmd.args(["python3", "-uc", &format!("import os, pathlib, time\npid = os.getpid()\npathlib.Path('child.pid').write_text(str(pid))\n{code}")]);
        cmd
    } else {
        holder(Path::new(env!("CARGO_BIN_EXE_secure-host-probe")))
    };
    let timeout = std::env::var("TIMEOUT_MS").unwrap().parse().unwrap();
    match start_read(
        command,
        Path::new("probe.pid"),
        Duration::from_millis(timeout),
    ) {
        Ok(pid) => fs::write("complete", pid.to_string()).unwrap(),
        Err(error) => {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
    }
    let start = Instant::now();
    while !Path::new("finish").exists() {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Probe {
    child: Child,
    dir: tempfile::TempDir,
}

impl Probe {
    fn start(code: Option<&str>, canary: bool, timeout_ms: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--exact", "launcher", "--nocapture"])
            .current_dir(dir.path())
            .env_clear()
            .env("TIMEOUT_MS", timeout_ms.to_string())
            .env("UNRELATED_VAR", "not for the holder")
            .env("RUNNER_TRACKING_ID", "read-probe-test")
            .env_remove("SECURE_HOST_READ_PROBE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(File::create(dir.path().join("stderr")).unwrap());
        if let Some(code) = code {
            command.env("CHILD_CODE", code);
        }
        if canary {
            command.env("SECURE_HOST_READ_PROBE", "not-a-secret");
        }
        Self {
            child: command.spawn().unwrap(),
            dir,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn wait(&mut self, limit: Duration) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(start.elapsed() < limit, "probe launcher did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(self.path("stderr")).unwrap()
    }

    fn ready(&mut self) {
        let start = Instant::now();
        while !self.path("complete").exists() {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "{}",
                self.stderr()
            );
            assert!(start.elapsed() < LIMIT, "probe never became ready");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn finish(&mut self) {
        fs::write(self.path("finish"), "done").unwrap();
        assert!(self.wait(LIMIT).success(), "{}", self.stderr());
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for name in ["probe.pid", "child.pid"] {
            if let Ok(text) = fs::read_to_string(self.path(name))
                && let Ok(pid) = text.trim().parse::<u32>()
                && pid > 1
            {
                let _ = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
}

#[test]
fn empty_runner_temp_is_rejected_before_startup() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_secure-host-probe"))
        .arg("read")
        .env_clear()
        .env("RUNNER_TEMP", "")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("RUNNER_TEMP must be set"));
    assert!(!dir.path().join("secure-host-read-probe.pid").exists());
}

#[test]
fn detached_probe_retains_exact_pid_environment_and_session() {
    let mut probe = Probe::start(None, true, 5000);
    probe.ready();
    let text = fs::read_to_string(probe.path("probe.pid")).unwrap();
    let pid: u32 = text.trim().parse().unwrap();
    assert_eq!(text, format!("{pid}\n"));
    let returned = fs::read_to_string(probe.path("complete")).unwrap();
    assert_eq!(
        returned,
        pid.to_string(),
        "API return must match published PID"
    );
    let environ = fs::read(format!("/proc/{pid}/environ")).unwrap();
    assert!(
        !environ
            .split(|b| *b == 0)
            .any(|entry| entry.starts_with(b"UNRELATED_VAR="))
    );
    for expected in [
        b"SECURE_HOST_READ_PROBE=not-a-secret".as_slice(),
        b"RUNNER_TRACKING_ID=read-probe-test".as_slice(),
    ] {
        assert!(environ.split(|b| *b == 0).any(|entry| entry == expected));
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    // comm may contain spaces: fields after its closing parenthesis start at 3.
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    assert_eq!(fields[3].parse::<u32>().unwrap(), pid, "session leader");
    probe.finish();
}

#[test]
fn publication_waits_for_readiness_not_just_a_live_pid_and_canary() {
    let mut probe = Probe::start(
        Some(
            "while not pathlib.Path('release').exists(): time.sleep(0.02)\nprint(pid)\ntime.sleep(10)",
        ),
        true,
        5000,
    );
    let start = Instant::now();
    while !probe.path("child.pid").exists() {
        assert!(
            probe.child.try_wait().unwrap().is_none(),
            "{}",
            probe.stderr()
        );
        assert!(start.elapsed() < LIMIT, "child did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(!probe.path("probe.pid").exists());
    assert!(probe.child.try_wait().unwrap().is_none());
    fs::write(probe.path("release"), "ready").unwrap();
    probe.ready();
    let actual = fs::read_to_string(probe.path("child.pid")).unwrap();
    assert_eq!(
        fs::read_to_string(probe.path("probe.pid")).unwrap(),
        format!("{actual}\n")
    );
    probe.finish();
}

#[test]
fn startup_failures_never_publish_a_pid_or_leave_the_launcher_hanging() {
    for (name, code, canary, timeout_ms, errors) in [
        ("timeout", "time.sleep(10)", true, 100, vec!["timed out"]),
        (
            "early exit",
            "raise SystemExit(1)",
            true,
            5000,
            vec!["exited", "disconnected"],
        ),
        (
            "wrong PID",
            "print(pid + 1); time.sleep(10)",
            true,
            5000,
            vec!["PID mismatch"],
        ),
        (
            "missing canary",
            "print(pid); time.sleep(10)",
            false,
            5000,
            vec!["missing the canary"],
        ),
    ] {
        let mut probe = Probe::start(Some(code), canary, timeout_ms);
        // In particular, timeout must exit with code 1, not stay on IPC until
        // killed by the test's deadline (the old separate subprocess test).
        assert_eq!(probe.wait(Duration::from_secs(3)).code(), Some(1), "{name}");
        assert!(!probe.path("probe.pid").exists(), "{name}");
        let stderr = probe.stderr();
        assert!(
            errors.iter().any(|error| stderr.contains(error)),
            "{name}: {stderr}"
        );
    }
}
