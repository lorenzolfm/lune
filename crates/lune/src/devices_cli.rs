use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use luned::api::{ListDevicesRequest, RevokeDeviceRequest, StartPairingRequest};
use tokio_stream::StreamExt as _;

use crate::daemon;
use crate::qr::QrCode;

#[derive(Args)]
pub struct DevicesArgs {
    #[command(subcommand)]
    pub action: Action,
}

#[derive(Subcommand)]
pub enum Action {
    #[command(
        about = "Issue a one-time pairing token (valid for 5 minutes), render a terminal QR code \
                 and lune://pair link, and wait until a phone claims it or the token expires"
    )]
    Pair,
    #[command(about = "List all devices currently in this machine's Tailscale allowlist")]
    List,
    #[command(
        about = "Remove a device StableID from this machine's allowlist, drop its active tailnet \
                 connection, and clear its push token"
    )]
    Revoke {
        #[arg(
            value_name = "ID",
            help = "The Tailscale StableID of the device to revoke"
        )]
        id: String,
    },
}

pub fn pairing_url(host: &str, token: &str) -> String {
    format!(
        "lune://pair?host={}&token={}",
        percent_encode_query(host),
        percent_encode_query(token)
    )
}

fn percent_encode_query(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

pub fn run(args: &DevicesArgs, folder: &Path) -> ExitCode {
    luned::tasks::shared().block_on(run_async(&args.action, folder))
}

async fn run_async(action: &Action, folder: &Path) -> ExitCode {
    let daemon = match daemon::running(folder).await {
        Ok(daemon) => daemon,
        Err(unreached) => {
            eprintln!("lune: {unreached}");
            return unreached.exit_code();
        }
    };

    match action {
        Action::Pair => pair(&daemon).await,
        Action::List => list(&daemon).await,
        Action::Revoke { id } => revoke(&daemon, id).await,
    }
}

async fn pair(daemon: &luned::Shared) -> ExitCode {
    let mut stream = match daemon
        .start_pairing(daemon::ASKING, StartPairingRequest {})
        .await
    {
        Ok(response) => response,
        Err(error) => {
            eprintln!("lune: {error}");
            return ExitCode::FAILURE;
        }
    };

    let first = match stream.next().await {
        Some(Ok(message)) => message,
        Some(Err(status)) => {
            eprintln!("lune: {}", status.message());
            return ExitCode::FAILURE;
        }
        None => {
            eprintln!("lune: pairing session ended before starting");
            return ExitCode::FAILURE;
        }
    };

    let Some(luned::api::start_pairing_response::Event::Started(started)) = first.event else {
        eprintln!("lune: unexpected pairing response from luned");
        return ExitCode::FAILURE;
    };

    let url = pairing_url(&started.host, &started.token);
    match QrCode::encode(url.as_bytes()) {
        Ok(qr) => print!("{}", qr.render_half_blocks()),
        Err(why) => eprintln!("lune: could not render QR code: {why}"),
    }
    let minutes = started.ttl_seconds / 60;
    let seconds = started.ttl_seconds % 60;
    println!("Scan the QR code in the Lune iOS app, or open this one-time link:");
    println!("{url}");
    println!(
        "Expires in {minutes}m {seconds:02}s. Waiting for phone to pair (Ctrl-C to cancel)..."
    );

    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    let signals_handle = match signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
    ]) {
        Ok(mut signals) => {
            let handle = signals.handle();
            std::thread::spawn(move || {
                if signals.forever().next().is_some() {
                    let _ = cancel_tx.send(());
                }
            });
            Some(handle)
        }
        Err(_) => None,
    };

    let code = tokio::select! {
        next = stream.next() => match next {
            Some(Ok(message)) => match message.event {
                Some(luned::api::start_pairing_response::Event::Claimed(device)) => {
                    if device.label.is_empty() {
                        println!("Paired {}.", device.id);
                    } else {
                        println!("Paired {} ({}).", device.id, device.label);
                    }
                    ExitCode::SUCCESS
                }
                Some(luned::api::start_pairing_response::Event::Expired(())) => {
                    eprintln!("Pairing token expired.");
                    ExitCode::FAILURE
                }
                _ => {
                    eprintln!("lune: unexpected pairing event from luned");
                    ExitCode::FAILURE
                }
            },
            Some(Err(status)) => {
                eprintln!("lune: {}", status.message());
                ExitCode::FAILURE
            }
            None => {
                eprintln!("lune: pairing session ended unexpectedly");
                ExitCode::FAILURE
            }
        },
        _ = cancel_rx => {
            drop(stream);
            println!("Pairing canceled.");
            ExitCode::FAILURE
        }
    };
    if let Some(handle) = signals_handle {
        handle.close();
    }
    code
}

async fn list(daemon: &luned::Shared) -> ExitCode {
    let response = match daemon
        .list_devices(daemon::ASKING, ListDevicesRequest {})
        .await
    {
        Ok(response) => response,
        Err(error) => {
            eprintln!("lune: {error}");
            return ExitCode::FAILURE;
        }
    };
    if response.devices.is_empty() {
        println!("No paired devices.");
        return ExitCode::SUCCESS;
    }
    for device in response.devices {
        if device.label.is_empty() {
            println!("{}", device.id);
        } else {
            println!("{}\t{}", device.id, device.label);
        }
    }
    ExitCode::SUCCESS
}

async fn revoke(daemon: &luned::Shared, id: &str) -> ExitCode {
    let trimmed = id.trim();
    let response = match daemon
        .revoke_device(
            daemon::ASKING,
            RevokeDeviceRequest {
                id: trimmed.to_owned(),
            },
        )
        .await
    {
        Ok(response) => response,
        Err(error) => {
            eprintln!("lune: {error}");
            return ExitCode::FAILURE;
        }
    };
    if response.removed {
        println!("Revoked {trimmed}.");
    } else {
        println!("{trimmed} was not paired.");
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_url_encodes_host_and_token() {
        assert_eq!(
            pairing_url("mac.tail1.ts.net", "abc_123-XYZ"),
            "lune://pair?host=mac.tail1.ts.net&token=abc_123-XYZ"
        );
        assert_eq!(
            pairing_url("fd7a:115c:a1e0::1", "tok+en"),
            "lune://pair?host=fd7a%3A115c%3Aa1e0%3A%3A1&token=tok%2Ben"
        );
    }
}
