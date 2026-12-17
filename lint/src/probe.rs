//! CI-only secure-host controls. The egress suite substitutes the transport,
//! not the requests or policy checks.
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::{
    Method,
    blocking::{Client, Request},
    header::HeaderMap,
};

/// Use only the bundle exported for Node, not the system trust store.
pub fn client(bundle: &Path) -> Result<reqwest::blocking::ClientBuilder> {
    let roots = reqwest::Certificate::from_pem_bundle(&std::fs::read(bundle)?)?;
    ensure!(!roots.is_empty(), "empty CA bundle");
    let mut client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    for ca in roots {
        client = client.add_root_certificate(ca);
    }
    Ok(client)
}

pub fn egress<B>(
    client: &Client,
    explicit_proxy: bool,
    allowed: &str,
    mut send: impl FnMut(Request) -> Result<(u16, HeaderMap, B)>,
    mut log: impl Write,
) -> Result<()> {
    ensure!(!explicit_proxy, "NODE_USE_ENV_PROXY must be unset");
    let mut request = |method: Method, url: &str| -> Result<_> {
        let mut builder = client
            .request(method.clone(), url)
            .timeout(Duration::from_secs(15));
        if method == Method::POST {
            builder = builder.body("probe");
        }
        let (status, headers, body) = send(builder.build()?)?;
        drop(body); // Don't read an origin-controlled body.
        ensure!(
            !matches!(status, 301 | 302 | 303 | 307 | 308),
            "unexpected redirect from {url}"
        );
        Ok((status, headers))
    };
    let root = "https://example.com/";
    let (status, _) = request(Method::GET, root)?;
    ensure!(status == 200, "GET: expected 200, got {status}");
    writeln!(log, "GET: allowed")?;
    let denied = |(status, headers): (u16, HeaderMap)| -> Result<()> {
        ensure!(
            status == 403
                && headers
                    .get("x-egress-denied")
                    .and_then(|h| h.to_str().ok())
                    .is_some_and(|h| h.contains("not in the write allowlist")),
            "expected proxy refusal, got {status}"
        );
        Ok(())
    };
    let forwarded = |(status, headers): (u16, HeaderMap)| -> Result<u16> {
        ensure!(
            status != 502 && !headers.contains_key("x-egress-denied"),
            "POST did not reach origin ({status})"
        );
        Ok(status)
    };
    denied(request(Method::POST, root)?)?;
    writeln!(log, "POST: refused by proxy")?;
    if !allowed.is_empty() {
        ensure!(allowed.starts_with('/'), "expected an origin path");
        let status = forwarded(request(
            Method::POST,
            &format!("https://example.com{allowed}"),
        )?)?;
        writeln!(
            log,
            "POST {allowed}: allowed by rule (origin answered {status})"
        )?;
    }
    let audit = request(
        Method::POST,
        "https://registry.npmjs.org/-/npm/v1/security/advisories/bulk",
    )?;
    if allowed.is_empty() {
        forwarded(audit)?;
        writeln!(log, "npm audit POST: allowed by default policy")?;
    } else {
        denied(audit)?;
        writeln!(log, "npm audit POST: refused by replacement policy")?;
    }
    Ok(())
}

/// `command` starts a new session and reports its own PID on stdout after exec.
pub fn start_read(mut command: Command, pid_file: &Path, timeout: Duration) -> Result<u32> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut pid = String::new();
        let result = BufReader::new(stdout.take(32))
            .read_line(&mut pid)
            .map(|_| pid);
        let _ = tx.send(result);
    });
    let result = (|| {
        let ready = rx
            .recv_timeout(timeout)
            .context("probe readiness timed out")??;
        ensure!(!ready.is_empty(), "probe disconnected before readiness");
        let pid = child.id();
        ensure!(ready == format!("{pid}\n"), "probe readiness PID mismatch");
        ensure!(child.try_wait()?.is_none(), "probe exited");
        let environ = std::fs::read(format!("/proc/{pid}/environ"))?;
        ensure!(
            environ
                .split(|&b| b == 0)
                .any(|v| v == b"SECURE_HOST_READ_PROBE=not-a-secret"),
            "probe environment is missing the canary"
        );
        ensure!(child.try_wait()?.is_none(), "probe exited");
        std::fs::write(pid_file, ready)?;
        Ok(pid)
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

pub fn holder(binary: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/setsid");
    cmd.arg(binary).arg("hold").env_clear();
    for name in ["SECURE_HOST_READ_PROBE", "RUNNER_TRACKING_ID"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd
}
