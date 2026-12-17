use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde_json::Value;
use std::{
    env,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr},
    process::{Command, Stdio},
};

fn status() -> Result<Value> {
    // Match setup.mjs's limits: a stalled CLI or a large peer snapshot must
    // not hang the step or exhaust memory. Only the CLI runs under sudo.
    const MAX_BYTES: u64 = 1024 * 1024;
    const FAILED: &str = "Could not read Tailscale status";
    let mut child = Command::new("/usr/bin/timeout")
        .args([
            "-k",
            "1s",
            "30s",
            "sudo",
            "-n",
            "/usr/local/bin/tailscale",
            "status",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context(FAILED)?;
    let mut bytes = Vec::new();
    let size = child
        .stdout
        .take()
        .unwrap()
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes);
    ensure!(
        child.wait().context(FAILED)?.success() && size.context(FAILED)? as u64 <= MAX_BYTES,
        FAILED
    );
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("Could not decode Tailscale status"))
}

fn proxy_address(proxy: &str) -> Result<Option<Ipv4Addr>> {
    if proxy.is_empty() {
        return Ok(None);
    }
    let url = Url::parse(proxy).context("Invalid inference proxy URL")?;
    let hostname = url.host_str().unwrap_or_default();
    if let Ok(ip) = hostname.parse() {
        return Ok(Some(ip));
    }
    // As in setup.mjs, leave other URL hosts unresolved, without using DNS.
    if !hostname.trim_end_matches('.').ends_with(".ts.net") {
        return Ok(None);
    }
    let host = hostname.strip_suffix('.').unwrap_or(hostname);
    ensure!(
        host.len() <= 253
            && host.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            }),
        "Invalid .ts.net inference proxy hostname"
    );

    let snapshot = status()?;
    let peers = snapshot["Peer"]
        .as_object()
        .context("Tailscale status has no Peer object")?;
    let mut matches = peers.values().filter(|peer| {
        peer["DNSName"]
            .as_str()
            .is_some_and(|name| name.strip_suffix('.').unwrap_or(name) == host)
    });
    let peer = matches
        .next()
        .context("No Tailscale peer matches the broker host")?;
    ensure!(matches.next().is_none(), "Ambiguous Tailscale broker peer");
    let ips = peer["TailscaleIPs"]
        .as_array()
        .context("Tailscale broker peer has no TailscaleIPs array")?;
    let mut first = None;
    for value in ips {
        let ip = value
            .as_str()
            .and_then(|ip| ip.parse().ok())
            .context("Tailscale broker peer has an invalid TailscaleIP")?;
        if let IpAddr::V4(ip) = ip {
            first.get_or_insert(ip);
        }
    }
    Ok(Some(
        first.context("Tailscale broker peer has no IPv4 address")?,
    ))
}

pub fn run() -> Result<()> {
    if let Some(ip) = proxy_address(&env::var("PROXY").unwrap_or_default())? {
        writeln!(super::tailscale::github_output()?, "proxy-address={ip}")
            .context("append GitHub output")?;
    }
    Ok(())
}
