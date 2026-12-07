use lune_domain::mux::TerminalKey;
use lune_protocol::ReadRowsCount;

pub use crate::mux::own::frames::RowsRead;
use crate::mux::own::server::Terminals;
pub use crate::mux::own::server::{RowsOutcome, ScreenDump};

pub fn terminal(key: TerminalKey) -> Result<ScreenDump, String> {
    Ok(Terminals.screen(key)?)
}

pub fn rows(
    key: TerminalKey,
    from: u32,
    count: ReadRowsCount,
    expected_epoch: Option<u64>,
) -> Result<RowsOutcome, String> {
    Ok(Terminals.read_rows(key, from, count, expected_epoch)?)
}
