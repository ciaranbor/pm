use std::num::NonZeroU16;
use std::time::Duration;

use crate::cli::ServeCommands;
use pm::commands::serve;
use pm::commands::serve_pair::{self, Pairing};
use pm::commands::{serve_install, serve_logs, serve_status};
use pm::error::Result;
use pm::state::devices::Devices;
use pm::state::paths;
use pm::state::project::GlobalConfig;
use pm::state::serve_files::ServeFiles;
use pm::tailscale::{self, Serving};

/// How long `tailscale serve --bg` may take before install gives up on it.
const TAILSCALE_SERVE_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) fn dispatch_serve(
    command: Option<ServeCommands>,
    port: Option<u16>,
    server: Option<&str>,
) -> Result<()> {
    let config_dir = paths::global_config_dir()?;
    let files = ServeFiles::global()?;
    match command {
        None => {
            let mut config = serve::Config::new(paths::global_projects_dir()?, files, server);
            let hosts = GlobalConfig::load(&config_dir)?.serve.push_hosts;
            config.push = serve::PushPolicy::new(&hosts);
            let port = match port {
                Some(port) => port,
                None => serve::configured_port(&config_dir)?,
            };
            serve::serve(config, port)
        }
        Some(ServeCommands::Pair { name, url }) => print_pairing(&serve_pair::pair(
            &files,
            &name,
            url.as_deref(),
            serve::configured_https_port(&config_dir)?,
        )?),
        Some(ServeCommands::Devices) => {
            let lines = pm::commands::serve_devices::devices(&files.devices())?;
            if lines.is_empty() {
                println!("No devices paired; `pm serve pair` pairs one.");
            }
            for line in lines {
                println!("{line}");
            }
            Ok(())
        }
        Some(ServeCommands::Revoke { device }) => {
            pm::commands::serve_revoke::revoke(&files, &device)?;
            println!("Revoked {device}.");
            Ok(())
        }
        Some(ServeCommands::Install {
            port,
            https_port,
            no_tailscale,
            pair,
        }) => install(
            &config_dir,
            &files,
            server,
            Ports { port, https_port },
            no_tailscale,
            pair,
        ),
        Some(ServeCommands::Uninstall) => {
            let https_port = serve::configured_https_port(&config_dir)?;
            if serve_install::uninstall()? {
                println!("Uninstalled the pm serve LaunchAgent.");
            } else {
                println!("No pm serve LaunchAgent was installed.");
            }
            println!(
                "`tailscale serve` is left as it is; `tailscale serve --https={https_port} off` \
                 stops it."
            );
            Ok(())
        }
        Some(ServeCommands::Status) => {
            let port = serve::configured_port(&config_dir)?;
            let https_port = serve::configured_https_port(&config_dir)?;
            let exe = std::env::current_exe()?;
            for line in serve_status::status(&paths::home_dir()?, &files, port, https_port, &exe) {
                println!("{line}");
            }
            Ok(())
        }
        Some(ServeCommands::Logs { lines, follow }) => {
            serve_logs::logs(&files.log(), lines, follow, &mut std::io::stdout())
        }
    }
}

/// Turn off pm's `tailscale serve` entry on HTTPS ports other than
/// `https_port`, now that pm is served at `url`, and say what paired devices
/// need, which includes leaving `saved_https_port` whether or not pm's entry
/// was still there.
fn move_off_old_ports(
    files: &ServeFiles,
    port: u16,
    https_port: u16,
    saved_https_port: u16,
    url: &str,
) {
    let mut moved = Vec::new();
    if saved_https_port != https_port {
        moved.push(saved_https_port);
    }
    for old in tailscale::pm_elsewhere(port, https_port) {
        match tailscale::off(old, TAILSCALE_SERVE_TIMEOUT) {
            Ok(()) => {
                println!("Turned off pm's `tailscale serve` entry on port {old}.");
                if !moved.contains(&old) {
                    moved.push(old);
                }
            }
            Err(e) => println!("`tailscale serve --https={old} off` failed: {e}"),
        }
    }
    let paired = Devices::load(&files.devices())
        .map(|d| d.devices.into_keys().collect::<Vec<_>>())
        .unwrap_or_default();
    if moved.is_empty() || paired.is_empty() {
        return;
    }
    moved.sort_unstable();
    let ports = moved
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    println!(
        "A device paired at port {ports} no longer reaches pm; pair it again at {url} \
         (`pm serve revoke <device>`, then `pm serve pair --name <device>`). Paired: {}.",
        paired.join(", ")
    );
}

fn print_pairing(pairing: &Pairing) -> Result<()> {
    println!("{}", pairing.qr()?);
    println!("url:    {}", pairing.url);
    println!("device: {}", pairing.device);
    println!("token:  {}", pairing.token);
    println!(
        "The token is shown only now; `pm serve revoke {}` withdraws it.",
        pairing.device
    );
    Ok(())
}

/// The ports `pm serve install` was given.
struct Ports {
    port: Option<NonZeroU16>,
    https_port: Option<NonZeroU16>,
}

fn install(
    config_dir: &std::path::Path,
    files: &ServeFiles,
    server: Option<&str>,
    ports: Ports,
    no_tailscale: bool,
    pair: Option<String>,
) -> Result<()> {
    serve_install::macos_only()?;
    if let Some(port) = ports.port {
        let mut config = GlobalConfig::load(config_dir)?;
        config.serve.port = Some(port);
        config.save(config_dir)?;
    }
    let port = serve::configured_port(config_dir)?;
    let saved_https_port = serve::configured_https_port(config_dir)?;
    let https_port = ports.https_port.map_or(saved_https_port, NonZeroU16::get);
    let installed = serve_install::install(server)?;
    println!("Installed {}.", installed.plist.display());
    match installed.started {
        Ok(pid) => println!("pm serve runs under launchd (pid {pid}) on 127.0.0.1:{port}."),
        Err(Some(holder)) => println!(
            "Another pm serve (pid {holder}) runs outside launchd; launchd's starts once it exits."
        ),
        Err(None) => println!("pm serve has not started yet; see `pm serve logs`."),
    }

    let mut serving = tailscale::check(port, https_port);
    let mut refused = !no_tailscale && matches!(serving, Serving::PortTaken(_));
    if serving == Serving::NotServing && !no_tailscale {
        match tailscale::serve(port, https_port, TAILSCALE_SERVE_TIMEOUT) {
            Ok(()) => serving = tailscale::check(port, https_port),
            Err(e) => {
                println!("`tailscale serve --bg --https={https_port} {port}` failed: {e}");
                refused = true;
            }
        }
    }
    if let Serving::Serving(url) = &serving
        && !no_tailscale
    {
        move_off_old_ports(files, port, https_port, saved_https_port, url);
    }
    println!("{}", serving.advice(port, https_port));
    let https_port = if https_port == saved_https_port {
        https_port
    } else if refused {
        println!("`[serve] https_port` stays {saved_https_port}.");
        saved_https_port
    } else {
        let mut config = GlobalConfig::load(config_dir)?;
        config.serve.https_port = ports.https_port;
        config.save(config_dir)?;
        https_port
    };

    if let Some(device) = pair {
        match serve_pair::pair(files, &device, None, https_port) {
            Ok(pairing) => print_pairing(&pairing)?,
            Err(e) => println!(
                "Not paired: {e}. `pm serve pair --name {device} --url <url>` pairs it with the URL the phone reaches."
            ),
        }
    }
    Ok(())
}
