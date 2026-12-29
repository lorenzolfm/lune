use std::env;
use std::fmt::Write as _;
use std::io::{self, IsTerminal as _};
use std::path::Path;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use luned::api::{ListDevicesRequest, RevokeDeviceRequest, StartPairingRequest};
use luned::log;
use tokio_stream::StreamExt as _;

use crate::daemon;
use crate::pairing::{DeviceId, StartedPairing, parse_listed_devices, sanitize_label};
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
            write!(encoded, "%{byte:02X}").expect("writing to String is infallible");
        }
    }
    assert!(encoded.is_ascii());
    assert!(encoded.len() >= input.len());
    encoded
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QrBanner<'a> {
    Render(&'a QrCode),
    NotTty,
    NoColor,
    DumbTerminal,
    TooNarrow { columns: u16, needed: usize },
    UnknownWidth { needed: usize },
    EncodeFailed,
}

fn no_color_enabled() -> bool {
    env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

fn dumb_terminal() -> bool {
    env::var_os("TERM").is_some_and(|value| value == "dumb")
}

fn decide_qr_banner(
    qr: Option<&QrCode>,
    is_tty: bool,
    no_color: bool,
    is_dumb: bool,
    terminal_columns: Option<u16>,
) -> QrBanner<'_> {
    let Some(qr) = qr else {
        return QrBanner::EncodeFailed;
    };
    let qr_width = qr.rendered_width();
    assert!(qr_width > 0);
    if !is_tty {
        return QrBanner::NotTty;
    }
    if no_color {
        return QrBanner::NoColor;
    }
    if is_dumb {
        return QrBanner::DumbTerminal;
    }
    match terminal_columns.filter(|&columns| columns > 0) {
        Some(columns) if usize::from(columns) < qr_width => QrBanner::TooNarrow {
            columns,
            needed: qr_width,
        },
        Some(_) => QrBanner::Render(qr),
        None => QrBanner::UnknownWidth { needed: qr_width },
    }
}

fn format_pair_banner(banner: QrBanner<'_>, url: &str, ttl_seconds: u32) -> String {
    assert_ne!(url, "");
    let mut out = String::new();
    match banner {
        QrBanner::Render(qr) => {
            out.push_str(&qr.render_half_blocks_ansi());
            writeln!(
                out,
                "Scan the QR code in the Lune iOS app, or open this one-time link:"
            )
            .expect("writing to String is infallible");
        }
        QrBanner::NotTty => {
            writeln!(
                out,
                "QR code omitted because stdout is not a terminal. Open this one-time link in the Lune iOS app:"
            )
            .expect("writing to String is infallible");
        }
        QrBanner::NoColor => {
            writeln!(
                out,
                "QR code omitted because NO_COLOR is set. Open this one-time link in the Lune iOS app:"
            )
            .expect("writing to String is infallible");
        }
        QrBanner::DumbTerminal => {
            writeln!(
                out,
                "QR code omitted because TERM=dumb does not support ANSI color. Open this one-time link in the Lune iOS app:"
            )
            .expect("writing to String is infallible");
        }
        QrBanner::TooNarrow { columns, needed } => {
            writeln!(
                out,
                "Terminal is too narrow for the QR code ({columns} columns; need at least {needed}). Widen the terminal or open this one-time link:"
            )
            .expect("writing to String is infallible");
        }
        QrBanner::UnknownWidth { needed } => {
            writeln!(
                out,
                "Could not determine terminal width (need at least {needed} columns for the QR code). Open this one-time link:"
            )
            .expect("writing to String is infallible");
        }
        QrBanner::EncodeFailed => {
            writeln!(out, "Open this one-time link in the Lune iOS app:")
                .expect("writing to String is infallible");
        }
    }
    let minutes = ttl_seconds / 60;
    let seconds = ttl_seconds % 60;
    writeln!(out, "{url}").expect("writing to String is infallible");
    writeln!(
        out,
        "Expires in {minutes}m {seconds:02}s. Waiting for phone to pair (Ctrl-C to cancel)..."
    )
    .expect("writing to String is infallible");
    out
}

pub fn run(args: &DevicesArgs, folder: &Path) -> ExitCode {
    luned::tasks::shared().block_on(run_async(&args.action, folder))
}

async fn run_async(action: &Action, folder: &Path) -> ExitCode {
    let parsed_revoke_id = match action {
        Action::Revoke { id } => match DeviceId::parse(id) {
            Ok(parsed) => Some(parsed),
            Err(why) => {
                eprintln!("lune: {why}");
                return ExitCode::FAILURE;
            }
        },
        Action::Pair | Action::List => None,
    };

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
        Action::Revoke { .. } => {
            let id = parsed_revoke_id.expect("revoke action parsed device id");
            revoke(&current.daemon, &id).await
        }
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

    let started = match StartedPairing::parse(&started.host, &started.token, started.ttl_seconds) {
        Ok(parsed) => parsed,
        Err(why) => {
            eprintln!("lune: {why}");
            return ExitCode::FAILURE;
        }
    };
    let url = started.url().as_str();
    let qr = match QrCode::encode(url.as_bytes()) {
        Ok(qr) => Some(qr),
        Err(why) => {
            eprintln!("lune: could not render QR code: {why}");
            None
        }
    };
    let is_tty = io::stdout().is_terminal();
    let columns = if is_tty {
        crossterm::terminal::size().ok().map(|(cols, _)| cols)
    } else {
        None
    };
    let banner = decide_qr_banner(
        qr.as_ref(),
        is_tty,
        no_color_enabled(),
        dumb_terminal(),
        columns,
    );
    print!(
        "{}",
        format_pair_banner(banner, url, started.ttl_seconds().get())
    );

    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    let signal_watcher = match signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
    ]) {
        Ok(mut signals) => {
            let handle = signals.handle();
            let thread = std::thread::spawn(move || {
                if signals.forever().next().is_some() {
                    let _ = cancel_tx.send(());
                }
            });
            Some((handle, thread))
        }
        Err(why) => {
            log::say(&format!("devices pair: failed to register signals: {why}"));
            None
        }
    };

    let code = tokio::select! {
        next = stream.next() => match next {
            Some(Ok(message)) => match message.event {
                Some(luned::api::start_pairing_response::Event::Claimed(device)) => {
                    match DeviceId::parse(&device.id) {
                        Ok(id) => {
                            let label = sanitize_label(&device.label);
                            if label.is_empty() {
                                println!("Paired {id}.");
                            } else {
                                println!("Paired {id} ({label}).");
                            }
                            ExitCode::SUCCESS
                        }
                        Err(why) => {
                            eprintln!("lune: invalid paired device id: {why}");
                            ExitCode::FAILURE
                        }
                    }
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
    if let Some((handle, thread)) = signal_watcher {
        handle.close();
        if thread.join().is_err() {
            log::say("devices pair: signal watcher thread panicked");
        }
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
    let devices = parse_listed_devices(response.devices);
    if devices.is_empty() {
        println!("No paired devices.");
        return ExitCode::SUCCESS;
    }
    for device in devices {
        if device.label.is_empty() {
            println!("{}", device.id);
        } else {
            println!("{}\t{}", device.id, device.label);
        }
    }
    ExitCode::SUCCESS
}

async fn revoke(daemon: &luned::Shared, id: &DeviceId) -> ExitCode {
    let response = match daemon
        .revoke_device(
            daemon::ASKING,
            RevokeDeviceRequest {
                id: id.as_str().to_owned(),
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
        println!("Revoked {id}.");
    } else {
        println!("{id} was not paired.");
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
    fn skips_qr_grid_when_not_tty_no_color_dumb_zero_width_unencodable_or_too_narrow() {
        let url = pairing_url("mac.tail1234.ts.net", "abcdefghijklmnopqrstuvwxyz012345");
        let qr = QrCode::encode(url.as_bytes()).unwrap();
        let width = qr.rendered_width();

        assert_eq!(
            decide_qr_banner(None, true, false, false, Some(120)),
            QrBanner::EncodeFailed
        );
        let encode_failed = format_pair_banner(QrBanner::EncodeFailed, &url, 300);
        assert!(!encode_failed.contains('\x1b'));
        assert!(!encode_failed.contains('█'));
        assert!(encode_failed.contains(&url));

        assert_eq!(
            decide_qr_banner(Some(&qr), false, false, false, Some(120)),
            QrBanner::NotTty
        );
        let non_tty = format_pair_banner(QrBanner::NotTty, &url, 300);
        assert!(!non_tty.contains('\x1b'));
        assert!(!non_tty.contains('█'));
        assert!(non_tty.contains(&url));

        assert_eq!(
            decide_qr_banner(Some(&qr), true, true, false, Some(120)),
            QrBanner::NoColor
        );
        let no_color = format_pair_banner(QrBanner::NoColor, &url, 300);
        assert!(!no_color.contains('\x1b'));
        assert!(!no_color.contains('█'));
        assert!(no_color.contains("NO_COLOR"));
        assert!(no_color.contains(&url));

        assert_eq!(
            decide_qr_banner(Some(&qr), true, false, true, Some(120)),
            QrBanner::DumbTerminal
        );
        let dumb = format_pair_banner(QrBanner::DumbTerminal, &url, 300);
        assert!(!dumb.contains('\x1b'));
        assert!(!dumb.contains('█'));
        assert!(dumb.contains("TERM=dumb"));
        assert!(dumb.contains(&url));

        assert_eq!(
            decide_qr_banner(Some(&qr), true, false, false, Some(0)),
            QrBanner::UnknownWidth { needed: width }
        );
        let zero_width = format_pair_banner(QrBanner::UnknownWidth { needed: width }, &url, 300);
        assert!(!zero_width.contains('\x1b'));
        assert!(zero_width.contains("Could not determine terminal width"));
        assert!(zero_width.contains(&url));

        let narrow_cols = u16::try_from(width - 1).expect("qr width fits in u16");
        assert_eq!(
            decide_qr_banner(Some(&qr), true, false, false, Some(narrow_cols)),
            QrBanner::TooNarrow {
                columns: narrow_cols,
                needed: width,
            }
        );
        let narrow = format_pair_banner(
            QrBanner::TooNarrow {
                columns: narrow_cols,
                needed: width,
            },
            &url,
            300,
        );
        assert!(!narrow.contains('\x1b'));
        assert!(!narrow.contains('█'));
        assert!(narrow.contains("narrow"));
        assert!(narrow.contains(&url));

        let exact_cols = u16::try_from(width).expect("qr width fits in u16");
        assert_eq!(
            decide_qr_banner(Some(&qr), true, false, false, Some(exact_cols)),
            QrBanner::Render(&qr)
        );
        let rendered = format_pair_banner(QrBanner::Render(&qr), &url, 300);
        assert!(rendered.contains("\x1b[38;5;16;48;5;231m"));
        assert!(rendered.contains("\x1b[0m"));
        assert!(rendered.contains(&url));
    }
}
