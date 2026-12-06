use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroU16;
use std::str::FromStr;

pub const FORWARDS_MAX: usize = 32;

pub const LISTENING_PORTS_MAX: usize = 128;

pub const TUNNEL_CONNS_MAX: usize = 64;

pub const TUNNEL_CHUNK_BYTES: usize = 32 * 1024;

pub const TUNNEL_PENDING_FRAMES_MAX: usize = 128;

pub const REMOTE_HOST_BYTES_MAX: usize = 255;

pub const PROCESS_NAME_BYTES_MAX: usize = 64;

pub const DEFAULT_BIND: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

pub const DEFAULT_REMOTE_HOST: &str = "127.0.0.1";

const _: () = {
    assert!(FORWARDS_MAX > 0);
    assert!(LISTENING_PORTS_MAX > 0);
    assert!(TUNNEL_CONNS_MAX > 0);
    assert!(TUNNEL_CHUNK_BYTES > 0);
    assert!(TUNNEL_CHUNK_BYTES <= crate::RPC_MESSAGE_BYTES_MAX / 4);
    assert!(TUNNEL_PENDING_FRAMES_MAX > 0);
    assert!(REMOTE_HOST_BYTES_MAX > 0);
    assert!(PROCESS_NAME_BYTES_MAX > 0);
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
        Self::new(raw).ok_or_else(|| "port 0 is not valid".to_owned())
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
        Ok(Self(trimmed.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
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
        if trimmed.is_empty() || trimmed == "*" {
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
                Some(idx) => (&rest[..idx], Some(rest[idx..].to_owned())),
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
        format!("{scheme}://{}:{local_port}{path}", bind.display_host())
    }
}

fn parse_host_port(authority: &str) -> Result<(RemoteHost, Port), String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| format!("missing closing bracket in {authority:?}"))?;
        let port_str = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("URL {authority:?} must include a port"))?;
        return Ok((RemoteHost::parse(host)?, port_str.parse()?));
    }
    let (host, port_str) = authority
        .rsplit_once(':')
        .ok_or_else(|| format!("URL {authority:?} must include a port"))?;
    Ok((RemoteHost::parse(host)?, port_str.parse()?))
}

#[must_use]
pub fn format_forward_url(bind: &str, local_port: u16) -> String {
    let bind = BindAddress::parse(bind).unwrap_or_else(|_| BindAddress::localhost());
    match Port::new(local_port) {
        Some(port) => bind.url(port),
        None => format!("http://{}:{local_port}", bind.display_host()),
    }
}

#[must_use]
pub fn clean_process_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if out.len() + ch.len_utf8() > PROCESS_NAME_BYTES_MAX {
            break;
        }
        out.push(ch);
    }
    out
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
    fn rejects_invalid_ports_and_hosts() {
        assert!(ForwardSpec::parse("").is_err());
        assert!(ForwardSpec::parse("0").is_err());
        assert!(ForwardSpec::parse("70000").is_err());
        assert!(ForwardSpec::parse("http://localhost/no-port").is_err());
        assert!(ForwardSpec::parse("ftp://localhost:21").is_err());
        assert!(BindAddress::parse("not-an-ip").is_err());
        assert_eq!(
            BindAddress::parse("*").unwrap().ip(),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        );
    }
}
