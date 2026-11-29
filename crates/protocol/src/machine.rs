use std::fmt;
use std::num::NonZeroU64;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MachineId(NonZeroU64);

impl MachineId {
    #[must_use]
    pub fn of(id: u64) -> Option<MachineId> {
        NonZeroU64::new(id).map(MachineId)
    }

    #[must_use]
    pub fn get(self) -> u64 {
        self.0.get()
    }

    #[must_use]
    pub fn told(id: Option<MachineId>) -> u64 {
        id.map_or(0, MachineId::get)
    }
}

impl fmt::Display for MachineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

impl FromStr for MachineId {
    type Err = String;

    fn from_str(text: &str) -> Result<MachineId, String> {
        let digit = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        if text.len() != 16 || !text.bytes().all(digit) {
            return Err(format!("{text:?} is not 16 hex digits"));
        }
        let id = u64::from_str_radix(text, 16).map_err(|error| format!("{text:?}: {error}"))?;
        let id = MachineId::of(id).ok_or_else(|| "0 is no machine's id".to_owned())?;
        assert_eq!(id.to_string(), text);
        Ok(id)
    }
}

#[must_use]
pub fn host_of(destination: &str) -> &str {
    let (authority, uri) = match destination.strip_prefix("ssh://") {
        Some(uri) => (uri.split('/').next().unwrap_or_default(), true),
        None => (destination, false),
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(bracketed) => bracketed
            .split_once(']')
            .map_or(bracketed, |(host, _)| host),
        None if uri => host.split_once(':').map_or(host, |(host, _)| host),
        None => host,
    };
    host.strip_suffix('.').unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_s_id_is_written_as_the_16_hex_digits_it_is_read_from() {
        let id = MachineId::of(0x00ab_cdef_0123_4567).unwrap();
        assert_eq!(id.to_string(), "00abcdef01234567");
        assert_eq!("00abcdef01234567".parse(), Ok(id));
        assert_eq!(MachineId::told(Some(id)), id.get());
        assert_eq!(MachineId::told(None), 0);
        assert_eq!(MachineId::of(0), None);
        for unread in [
            "",
            "abc",
            "00ABCDEF01234567",
            "0000000000000000",
            "+0abcdef01234567",
        ] {
            assert!(unread.parse::<MachineId>().is_err(), "{unread:?}");
        }
    }

    #[test]
    fn a_destination_s_host_is_what_follows_the_user_and_leads_the_port() {
        let hosts = [
            ("nixos", "nixos"),
            ("lorenzo@nixos", "nixos"),
            ("lorenzo@nixos.lan.", "nixos.lan"),
            ("ssh://lorenzo@nixos.lan:22/", "nixos.lan"),
            ("ssh://nixos", "nixos"),
            ("lorenzo@[fd7a::7]", "fd7a::7"),
            ("ssh://lorenzo@[fd7a::7]:22", "fd7a::7"),
            ("fd7a::7", "fd7a::7"),
            ("lorenzo@", ""),
        ];
        for (destination, host) in hosts {
            assert_eq!(host_of(destination), host, "{destination}");
        }
    }
}
