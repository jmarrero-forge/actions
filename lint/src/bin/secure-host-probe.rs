use std::{env, io, path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use runner_labels::probe;

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("read") => {
            let temp = env::var_os("RUNNER_TEMP")
                .filter(|s| !s.is_empty())
                .context("RUNNER_TEMP must be set")?;
            let path = Path::new(&temp).join("secure-host-read-probe.pid");
            probe::start_read(
                probe::holder(&env::current_exe()?),
                &path,
                Duration::from_secs(5),
            )?;
        }
        Some("hold") => {
            println!("{}", std::process::id());
            std::thread::sleep(Duration::from_secs(600));
        }
        Some("egress") => {
            let bundle =
                env::var_os("NODE_EXTRA_CA_CERTS").context("NODE_EXTRA_CA_CERTS must be set")?;
            let client = probe::client(Path::new(&bundle))?.build()?;
            probe::egress(
                &client,
                env::var_os("NODE_USE_ENV_PROXY").is_some_and(|s| !s.is_empty()),
                &args.next().unwrap_or_default(),
                |req| {
                    let resp = client.execute(req)?;
                    Ok((resp.status().as_u16(), resp.headers().clone(), resp))
                },
                io::stdout(),
            )?;
        }
        _ => bail!("expected read or egress [allowed-path]"),
    }
    Ok(())
}
