use lune_domain::mux::TerminalKey;

pub use crate::mux::own::frames::RowsRead;
pub use crate::mux::own::server::ScreenDump;
use crate::mux::own::server::Terminals;

pub fn terminal(key: TerminalKey) -> Result<ScreenDump, String> {
    Ok(Terminals.screen(key)?)
}

pub fn rows(key: TerminalKey, from: u32, count: u32) -> Result<RowsRead, String> {
    Ok(Terminals.read_rows(key, from, count)?)
}
