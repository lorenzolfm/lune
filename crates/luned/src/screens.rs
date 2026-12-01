use lune_domain::mux::TerminalKey;

pub use crate::mux::own::server::ScreenDump;
use crate::mux::own::server::Terminals;

pub fn terminal(key: TerminalKey) -> Result<ScreenDump, String> {
    Ok(Terminals.screen(key)?)
}
