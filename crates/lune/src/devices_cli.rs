use std::env;
use std::fmt::Write as _;
use std::io::{self, IsTerminal as _};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QrDisplay {
    Render,
    NotTty,
    NoColor,
    TooNarrow { columns: u16, needed: usize },
    UnknownWidth { needed: usize },
}

fn no_color_enabled() -> bool {
    env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

fn decide_qr_display(
    is_tty: bool,
    no_color: bool,
    terminal_columns: Option<u16>,
    qr_width: usize,
) -> QrDisplay {
    if !is_tty {
        return QrDisplay::NotTty;
    }
    if no_color {
        return QrDisplay::NoColor;
    }
    match terminal_columns {
        Some(columns) if usize::from(columns) < qr_width => QrDisplay::TooNarrow {
            columns,
            needed: qr_width,
        },
        Some(_) => QrDisplay::Render,
        None => QrDisplay::UnknownWidth { needed: qr_width },
    }
}

fn format_pair_banner(
    qr: Option<&QrCode>,
    url: &str,
    ttl_seconds: u32,
    display: QrDisplay,
) -> String {
    let mut out = String::new();
    match (qr, display) {
        (Some(qr), QrDisplay::Render) => {
            out.push_str(&qr.render_half_blocks_ansi());
            let _ = writeln!(
                out,
                "Scan the QR code in the Lune iOS app, or open this one-time link:"
            );
        }
        (Some(_), QrDisplay::NotTty) => {
            let _ = writeln!(
                out,
                "QR code omitted because stdout is not a terminal. Open this one-time link in the Lune iOS app:"
            );
        }
        (Some(_), QrDisplay::NoColor) => {
            let _ = writeln!(
                out,
                "QR code omitted because NO_COLOR is set. Open this one-time link in the Lune iOS app:"
            );
        }
        (Some(_), QrDisplay::TooNarrow { columns, needed }) => {
            let _ = writeln!(
                out,
                "Terminal is too narrow for the QR code ({columns} columns; need at least {needed}). Widen the terminal or open this one-time link:"
            );
        }
        (Some(_), QrDisplay::UnknownWidth { needed }) => {
            let _ = writeln!(
                out,
                "Could not determine terminal width (need at least {needed} columns for the QR code). Open this one-time link:"
            );
        }
        (None, _) => {
            let _ = writeln!(out, "Open this one-time link in the Lune iOS app:");
        }
    }
    let minutes = ttl_seconds / 60;
    let seconds = ttl_seconds % 60;
    let _ = writeln!(out, "{url}");
    let _ = writeln!(
        out,
        "Expires in {minutes}m {seconds:02}s. Waiting for phone to pair (Ctrl-C to cancel)..."
    );
    out
}

pub fn run(args: &DevicesArgs, folder: &Path) -> ExitCode {
    luned::tasks::shared().block_on(run_async(&args.action, folder))
}

async fn run_async(action: &Action, folder: &Path) -> ExitCode {
    let current = match daemon::current(folder).await {
        Ok(current) => current,
        Err(error) => {
            eprintln!("lune: {error}");
            return ExitCode::FAILURE;
        }
    };

    match action {
        Action::Pair => pair(&current.daemon).await,
        Action::List => list(&current.daemon).await,
        Action::Revoke { id } => revoke(&current.daemon, id).await,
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
    let qr = match QrCode::encode(url.as_bytes()) {
        Ok(qr) => Some(qr),
        Err(why) => {
            eprintln!("lune: could not render QR code: {why}");
            None
        }
    };
    let display = match &qr {
        Some(qr) => {
            let is_tty = io::stdout().is_terminal();
            let columns = if is_tty {
                crossterm::terminal::size().ok().map(|(cols, _)| cols)
            } else {
                None
            };
            decide_qr_display(is_tty, no_color_enabled(), columns, qr.rendered_width())
        }
        None => QrDisplay::NotTty,
    };
    print!(
        "{}",
        format_pair_banner(qr.as_ref(), &url, started.ttl_seconds, display)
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

    #[test]
    fn skips_qr_grid_when_not_tty_no_color_or_too_narrow() {
        let url = pairing_url("mac.tail1234.ts.net", "abcdefghijklmnopqrstuvwxyz012345");
        let qr = QrCode::encode(url.as_bytes()).unwrap();
        let width = qr.rendered_width();

        assert_eq!(
            decide_qr_display(false, false, Some(120), width),
            QrDisplay::NotTty
        );
        let non_tty = format_pair_banner(Some(&qr), &url, 300, QrDisplay::NotTty);
        assert!(!non_tty.contains('\x1b'));
        assert!(!non_tty.contains('█'));
        assert!(non_tty.contains(&url));

        assert_eq!(
            decide_qr_display(true, true, Some(120), width),
            QrDisplay::NoColor
        );
        let no_color = format_pair_banner(Some(&qr), &url, 300, QrDisplay::NoColor);
        assert!(!no_color.contains('\x1b'));
        assert!(!no_color.contains('█'));
        assert!(no_color.contains("NO_COLOR"));
        assert!(no_color.contains(&url));

        let narrow_cols = (width - 1) as u16;
        assert_eq!(
            decide_qr_display(true, false, Some(narrow_cols), width),
            QrDisplay::TooNarrow {
                columns: narrow_cols,
                needed: width,
            }
        );
        let narrow = format_pair_banner(
            Some(&qr),
            &url,
            300,
            QrDisplay::TooNarrow {
                columns: narrow_cols,
                needed: width,
            },
        );
        assert!(!narrow.contains('\x1b'));
        assert!(!narrow.contains('█'));
        assert!(narrow.contains("narrow"));
        assert!(narrow.contains(&url));

        assert_eq!(
            decide_qr_display(true, false, Some(width as u16), width),
            QrDisplay::Render
        );
        let rendered = format_pair_banner(Some(&qr), &url, 300, QrDisplay::Render);
        assert!(rendered.contains("\x1b[30;107m"));
        assert!(rendered.contains("\x1b[0m"));
        assert!(rendered.contains(&url));
    }
}
