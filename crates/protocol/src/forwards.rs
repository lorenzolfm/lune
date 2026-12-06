use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::num::{NonZeroU16, NonZeroU64};
use std::str::FromStr;

use crate::v1::{ActiveForward, TerminalKey};

pub const FORWARDS_MAX: usize = 32;

pub const LISTENING_PORTS_MAX: usize = 128;

pub const TUNNEL_CONNS_MAX: usize = 64;

pub const TUNNEL_CHUNK_BYTES: usize = 32 * 1024;

pub const TUNNEL_PENDING_FRAMES_MAX: usize = 128;

pub const TUNNEL_WINDOW_REFILL_FRAMES: usize = TUNNEL_PENDING_FRAMES_MAX / 4;

pub const REMOTE_HOST_BYTES_MAX: usize = 255;

pub const PROCESS_NAME_BYTES_MAX: usize = 64;

pub const PROCESS_NAME_SCAN_CHARS_MAX: usize = PROCESS_NAME_BYTES_MAX * 4;

pub const URL_PATH_BYTES_MAX: usize = 2048;

pub const DEFAULT_BIND: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

pub const DEFAULT_REMOTE_HOST: &str = "127.0.0.1";

const _: () = {
    assert!(FORWARDS_MAX > 0);
    assert!(LISTENING_PORTS_MAX > 0);
    assert!(TUNNEL_CONNS_MAX > 0);
    assert!(TUNNEL_CHUNK_BYTES > 0);
    assert!(TUNNEL_CHUNK_BYTES <= crate::RPC_MESSAGE_BYTES_MAX / 4);
    assert!(TUNNEL_PENDING_FRAMES_MAX > 0);
    assert!(TUNNEL_PENDING_FRAMES_MAX.is_multiple_of(4));
    assert!(TUNNEL_WINDOW_REFILL_FRAMES > 0);
    assert!(TUNNEL_WINDOW_REFILL_FRAMES < TUNNEL_PENDING_FRAMES_MAX);
    assert!(REMOTE_HOST_BYTES_MAX > 0);
    assert!(PROCESS_NAME_BYTES_MAX > 0);
    assert!(PROCESS_NAME_SCAN_CHARS_MAX >= PROCESS_NAME_BYTES_MAX);
    assert!(URL_PATH_BYTES_MAX > 0);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Port(NonZeroU16);

impl Port {
    #[must_use]
    pub const fn new(port: u16) -> Option<Self> {
        match NonZeroU16::new(port) {
            Some(port) => Some(Self(port)),
            None => None,
        }
    }

    pub fn of_api(raw: u32) -> Result<Self, String> {
        let port = u16::try_from(raw)
            .ok()
            .and_then(Self::new)
            .ok_or_else(|| format!("port {raw} must be between 1 and 65535"))?;
        assert_eq!(port.to_api(), raw);
        Ok(port)
    }

    #[must_use]
    pub const fn get(self) -> u16 {
        self.0.get()
    }

    #[must_use]
    pub const fn to_api(self) -> u32 {
        self.0.get() as u32
    }
}

impl FromStr for Port {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let raw: u16 = text
            .trim()
            .parse()
            .map_err(|_| format!("{text:?} is not a port between 1 and 65535"))?;
        let port = Self::new(raw).ok_or_else(|| "port 0 is not valid".to_owned())?;
        assert_eq!(port.get(), raw);
        Ok(port)
    }
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RemoteHost(String);

impl RemoteHost {
    #[must_use]
    pub fn localhost() -> Self {
        Self(DEFAULT_REMOTE_HOST.to_owned())
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let trimmed = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(trimmed);
        if trimmed.is_empty() {
            return Err("remote host cannot be empty".to_owned());
        }
        if trimmed.len() > REMOTE_HOST_BYTES_MAX {
            return Err(format!("remote host exceeds {REMOTE_HOST_BYTES_MAX} bytes"));
        }
        if trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '/')
        {
            return Err(format!("remote host {raw:?} has invalid characters"));
        }
        assert_ne!(trimmed, "");
        assert!(trimmed.len() <= REMOTE_HOST_BYTES_MAX);
        Ok(Self(trimmed.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        assert_ne!(self.0, "");
        assert!(self.0.len() <= REMOTE_HOST_BYTES_MAX);
        &self.0
    }

    #[must_use]
    pub fn is_default_loopback(&self) -> bool {
        self.0 == DEFAULT_REMOTE_HOST || self.0.eq_ignore_ascii_case("localhost") || self.0 == "::1"
    }
}

impl fmt::Display for RemoteHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BindAddress(IpAddr);

impl BindAddress {
    #[must_use]
    pub const fn localhost() -> Self {
        Self(DEFAULT_BIND)
    }

    #[must_use]
    pub const fn of(ip: IpAddr) -> Self {
        Self(ip)
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("bind address cannot be empty".to_owned());
        }
        if trimmed == "*" {
            return Ok(Self(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        }
        if trimmed.eq_ignore_ascii_case("localhost") {
            return Ok(Self::localhost());
        }
        let unbracketed = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(trimmed);
        let ip: IpAddr = unbracketed
            .parse()
            .map_err(|_| format!("bind address {raw:?} is not an IP address"))?;
        Ok(Self(ip))
    }

    #[must_use]
    pub const fn ip(self) -> IpAddr {
        self.0
    }

    #[must_use]
    pub fn display_host(self) -> String {
        match self.0 {
            IpAddr::V4(ip) if ip.is_loopback() || ip.is_unspecified() => "localhost".to_owned(),
            IpAddr::V6(ip) if ip.is_loopback() || ip.is_unspecified() => "localhost".to_owned(),
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        }
    }

    #[must_use]
    pub fn url(self, port: Port) -> String {
        format!("http://{}:{port}", self.display_host())
    }
}

impl fmt::Display for BindAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forward {
    pub id: NonZeroU64,
    pub destination: String,
    pub bind_address: BindAddress,
    pub local_port: Port,
    pub remote_host: RemoteHost,
    pub remote_port: Port,
    pub process_name: Option<String>,
    pub terminal: Option<TerminalKey>,
}

impl Forward {
    pub fn parse_api(raw: &ActiveForward) -> Result<Self, String> {
        let id = NonZeroU64::new(raw.id).ok_or_else(|| "forward id cannot be 0".to_owned())?;
        let destination = raw.destination.trim();
        if destination.is_empty() {
            return Err("forward destination cannot be empty".to_owned());
        }
        let bind_address = BindAddress::parse(&raw.bind_address)?;
        let local_port = Port::of_api(raw.local_port)?;
        let remote_host = RemoteHost::parse(&raw.remote_host)?;
        let remote_port = Port::of_api(raw.remote_port)?;
        let process_name = raw
            .process_name
            .as_deref()
            .map(clean_process_name)
            .filter(|name| !name.is_empty());
        assert!(id.get() > 0);
        assert!(local_port.get() > 0);
        assert!(remote_port.get() > 0);
        Ok(Self {
            id,
            destination: destination.to_owned(),
            bind_address,
            local_port,
            remote_host,
            remote_port,
            process_name,
            terminal: raw.terminal,
        })
    }

    #[must_use]
    pub fn url(&self) -> String {
        self.bind_address.url(self.local_port)
    }

    #[must_use]
    pub fn remote_label(&self) -> String {
        if self.remote_host.as_str() == DEFAULT_REMOTE_HOST {
            format!(":{}", self.remote_port)
        } else {
            format!("{}:{}", self.remote_host, self.remote_port)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardSpec {
    pub local_port: Option<Port>,
    pub remote_host: RemoteHost,
    pub remote_port: Port,
    pub scheme: Option<String>,
    pub path: Option<String>,
}

impl ForwardSpec {
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("enter a port number (e.g. 3000 or 8080:3000)".to_owned());
        }
        if let Some((scheme, rest)) = trimmed.split_once("://") {
            let scheme = scheme.to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return Err(format!("unsupported URL scheme {scheme:?}"));
            }
            let (authority, path) = match rest.find(['/', '?', '#']) {
                Some(index) => {
                    let tail = &rest[index..];
                    validate_url_path(tail)?;
                    (&rest[..index], Some(tail.to_owned()))
                }
                None => (rest, None),
            };
            let (host, port) = parse_host_port(authority)?;
            return Ok(Self {
                local_port: None,
                remote_host: host,
                remote_port: port,
                scheme: Some(scheme),
                path,
            });
        }
        if let Ok(port) = trimmed.parse::<Port>() {
            return Ok(Self {
                local_port: None,
                remote_host: RemoteHost::localhost(),
                remote_port: port,
                scheme: None,
                path: None,
            });
        }
        if let Some((left, right)) = trimmed.rsplit_once(':') {
            let remote_port: Port = right.parse()?;
            if let Ok(local_port) = left.parse::<Port>() {
                return Ok(Self {
                    local_port: Some(local_port),
                    remote_host: RemoteHost::localhost(),
                    remote_port,
                    scheme: None,
                    path: None,
                });
            }
            if let Some((local_part, host_part)) = left.split_once(':')
                && let Ok(local_port) = local_part.parse::<Port>()
            {
                let remote_host = RemoteHost::parse(host_part)?;
                return Ok(Self {
                    local_port: Some(local_port),
                    remote_host,
                    remote_port,
                    scheme: None,
                    path: None,
                });
            }
            let remote_host = RemoteHost::parse(left)?;
            return Ok(Self {
                local_port: None,
                remote_host,
                remote_port,
                scheme: None,
                path: None,
            });
        }
        Err(format!(
            "cannot read {input:?} as a port (try 3000, 8080:3000, or host:3000)"
        ))
    }

    #[must_use]
    pub fn format_url(&self, bind: BindAddress, local_port: Port) -> String {
        let scheme = self.scheme.as_deref().unwrap_or("http");
        let path = self.path.as_deref().unwrap_or("");
        assert!(scheme == "http" || scheme == "https");
        assert!(path.len() <= URL_PATH_BYTES_MAX);
        format!("{scheme}://{}:{local_port}{path}", bind.display_host())
    }
}

fn validate_url_path(path: &str) -> Result<(), String> {
    if path.len() > URL_PATH_BYTES_MAX {
        return Err(format!("URL path exceeds {URL_PATH_BYTES_MAX} bytes"));
    }
    if path.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err("URL path contains whitespace or control characters".to_owned());
    }
    assert!(path.len() <= URL_PATH_BYTES_MAX);
    Ok(())
}

fn parse_host_port(authority: &str) -> Result<(RemoteHost, Port), String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| format!("missing closing bracket in {authority:?}"))?;
        let port_text = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("URL {authority:?} must include a port"))?;
        return Ok((RemoteHost::parse(host)?, port_text.parse()?));
    }
    let (host, port_text) = authority
        .rsplit_once(':')
        .ok_or_else(|| format!("URL {authority:?} must include a port"))?;
    Ok((RemoteHost::parse(host)?, port_text.parse()?))
}

#[must_use]
pub fn clean_process_name(raw: &str) -> String {
    let mut cleaned = String::new();
    for ch in raw.trim().chars().take(PROCESS_NAME_SCAN_CHARS_MAX) {
        if ch.is_control() {
            continue;
        }
        if cleaned.len() + ch.len_utf8() > PROCESS_NAME_BYTES_MAX {
            break;
        }
        cleaned.push(ch);
    }
    assert!(cleaned.len() <= PROCESS_NAME_BYTES_MAX);
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_port_local_mapping_host_port_and_urls() {
        let plain = ForwardSpec::parse("3000").unwrap();
        assert_eq!(plain.local_port, None);
        assert_eq!(plain.remote_host.as_str(), "127.0.0.1");
        assert_eq!(plain.remote_port.get(), 3000);

        let mapped = ForwardSpec::parse("8080:3000").unwrap();
        assert_eq!(mapped.local_port.map(Port::get), Some(8080));
        assert_eq!(mapped.remote_host.as_str(), "127.0.0.1");
        assert_eq!(mapped.remote_port.get(), 3000);

        let host_port = ForwardSpec::parse("localhost:5173").unwrap();
        assert_eq!(host_port.local_port, None);
        assert_eq!(host_port.remote_host.as_str(), "localhost");
        assert_eq!(host_port.remote_port.get(), 5173);

        let full = ForwardSpec::parse("9000:10.0.0.2:8000").unwrap();
        assert_eq!(full.local_port.map(Port::get), Some(9000));
        assert_eq!(full.remote_host.as_str(), "10.0.0.2");
        assert_eq!(full.remote_port.get(), 8000);

        let url = ForwardSpec::parse("https://localhost:3000/app?tab=1").unwrap();
        assert_eq!(url.local_port, None);
        assert_eq!(url.remote_host.as_str(), "localhost");
        assert_eq!(url.remote_port.get(), 3000);
        assert_eq!(
            url.format_url(BindAddress::localhost(), Port::new(4000).unwrap()),
            "https://localhost:4000/app?tab=1"
        );
    }

    #[test]
    fn rejects_invalid_ports_hosts_bind_addresses_and_url_paths() {
        assert!(ForwardSpec::parse("").is_err());
        assert!(ForwardSpec::parse("0").is_err());
        assert!(ForwardSpec::parse("70000").is_err());
        assert!(ForwardSpec::parse("http://localhost/no-port").is_err());
        assert!(ForwardSpec::parse("ftp://localhost:21").is_err());
        assert!(ForwardSpec::parse("http://localhost:3000/has space").is_err());
        assert!(ForwardSpec::parse("http://localhost:3000/has\nnewline").is_err());
        let huge_path = format!(
            "http://localhost:3000/{}",
            "a".repeat(URL_PATH_BYTES_MAX + 1)
        );
        assert!(ForwardSpec::parse(&huge_path).is_err());
        assert!(BindAddress::parse("").is_err());
        assert!(BindAddress::parse("   ").is_err());
        assert!(BindAddress::parse("not-an-ip").is_err());
        assert_eq!(
            BindAddress::parse("*").unwrap().ip(),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        );
    }

    #[test]
    fn validates_active_forward_at_boundary_and_bounds_process_name_scan() {
        let valid = ActiveForward {
            id: 4,
            destination: "vps".to_owned(),
            bind_address: "127.0.0.1".to_owned(),
            local_port: 3000,
            remote_host: "127.0.0.1".to_owned(),
            remote_port: 3000,
            process_name: Some("node".to_owned()),
            terminal: None,
        };
        let parsed = Forward::parse_api(&valid).unwrap();
        assert_eq!(parsed.url(), "http://localhost:3000");
        assert_eq!(parsed.remote_label(), ":3000");

        let zero_port = ActiveForward {
            local_port: 0,
            ..valid.clone()
        };
        assert!(Forward::parse_api(&zero_port).is_err());

        let zero_id = ActiveForward { id: 0, ..valid };
        assert!(Forward::parse_api(&zero_id).is_err());

        let control_flood = format!("{}node", "\x01".repeat(PROCESS_NAME_SCAN_CHARS_MAX + 10));
        assert_eq!(clean_process_name(&control_flood), "");
    }
}
