use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::num::{NonZeroU16, NonZeroU64};
use std::str::FromStr;

pub const FORWARDS_MAX: usize = 32;

pub const LISTENING_PORTS_MAX: usize = 128;

pub const TUNNEL_CONNECTIONS_MAX: usize = 64;

pub const TUNNEL_CHUNK_BYTES: usize = 32 * 1024;

pub const TUNNEL_PENDING_FRAMES_MAX: usize = 128;

pub const TUNNEL_WINDOW_REFILL_FRAMES: usize = TUNNEL_PENDING_FRAMES_MAX / 4;

pub const REMOTE_HOST_BYTES_MAX: usize = 255;

pub const REMOTE_HOST_INPUT_BYTES_MAX: usize = REMOTE_HOST_BYTES_MAX + 2;

pub const BIND_ADDRESS_BYTES_MAX: usize = 64;

pub const PROCESS_NAME_BYTES_MAX: usize = 64;

pub const PROCESS_NAME_SCAN_CHARS_MAX: usize = PROCESS_NAME_BYTES_MAX * 4;

pub const URL_PATH_BYTES_MAX: usize = 2048;

pub const FORWARD_SPEC_BYTES_MAX: usize = REMOTE_HOST_INPUT_BYTES_MAX + URL_PATH_BYTES_MAX + 32;

pub const BIND_DEFAULT: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

const _: () = {
    assert!(FORWARDS_MAX > 0);
    assert!(LISTENING_PORTS_MAX > 0);
    assert!(TUNNEL_CONNECTIONS_MAX > 0);
    assert!(TUNNEL_CHUNK_BYTES > 0);
    assert!(TUNNEL_CHUNK_BYTES <= crate::RPC_MESSAGE_BYTES_MAX / 4);
    assert!(TUNNEL_PENDING_FRAMES_MAX > 0);
    assert!(TUNNEL_PENDING_FRAMES_MAX.is_multiple_of(4));
    assert!(TUNNEL_WINDOW_REFILL_FRAMES > 0);
    assert!(TUNNEL_WINDOW_REFILL_FRAMES < TUNNEL_PENDING_FRAMES_MAX);
    assert!(REMOTE_HOST_BYTES_MAX > 0);
    assert!(REMOTE_HOST_INPUT_BYTES_MAX >= REMOTE_HOST_BYTES_MAX + 2);
    assert!(BIND_ADDRESS_BYTES_MAX > 0);
    assert!(PROCESS_NAME_BYTES_MAX > 0);
    assert!(PROCESS_NAME_SCAN_CHARS_MAX >= PROCESS_NAME_BYTES_MAX);
    assert!(URL_PATH_BYTES_MAX > 0);
    assert!(FORWARD_SPEC_BYTES_MAX > REMOTE_HOST_INPUT_BYTES_MAX + URL_PATH_BYTES_MAX);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ForwardId(NonZeroU64);

impl ForwardId {
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        match NonZeroU64::new(raw) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }

    #[must_use]
    pub const fn from_non_zero(id: NonZeroU64) -> Self {
        Self(id)
    }

    pub fn of_api(raw: u64) -> Result<Self, String> {
        Self::new(raw).ok_or_else(|| "forward id cannot be 0".to_owned())
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for ForwardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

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
pub struct HostName(String);

impl HostName {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("remote host cannot be empty".to_owned());
        }
        if trimmed.len() > REMOTE_HOST_BYTES_MAX {
            return Err(format!("remote host exceeds {REMOTE_HOST_BYTES_MAX} bytes"));
        }
        if trimmed.parse::<IpAddr>().is_ok() {
            return Err(format!(
                "remote host {raw:?} is an IP address, not a hostname"
            ));
        }
        if trimmed.starts_with('.') || trimmed.contains("..") {
            return Err(format!("remote host {raw:?} is not a valid hostname"));
        }
        let valid_chars = trimmed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'));
        if !valid_chars {
            return Err(format!("remote host {raw:?} has invalid characters"));
        }
        if is_numeric_host(trimmed) {
            return Err(format!(
                "remote host {raw:?} is a numeric address shorthand, not a hostname"
            ));
        }
        let normalized = trimmed.to_ascii_lowercase();
        assert_ne!(normalized, "");
        assert!(normalized.len() <= REMOTE_HOST_BYTES_MAX);
        Ok(Self(normalized))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        assert_ne!(self.0, "");
        assert!(self.0.len() <= REMOTE_HOST_BYTES_MAX);
        &self.0
    }
}

fn is_numeric_host(host: &str) -> bool {
    let without_trailing_dot = host.strip_suffix('.').unwrap_or(host);
    if without_trailing_dot.is_empty() {
        return true;
    }
    without_trailing_dot.split('.').all(is_numeric_label)
}

fn is_numeric_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if let Some(hex) = label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"))
    {
        return !hex.is_empty() && hex.bytes().all(|byte| byte.is_ascii_hexdigit());
    }
    label.bytes().all(|byte| byte.is_ascii_digit())
}

impl fmt::Display for HostName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DialIp(IpAddr);

impl DialIp {
    #[must_use]
    pub fn new(ip: IpAddr) -> Option<Self> {
        let canonical = ip.to_canonical();
        (!canonical.is_unspecified()).then_some(Self(canonical))
    }

    #[must_use]
    pub const fn ip(self) -> IpAddr {
        self.0
    }
}

impl fmt::Display for DialIp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RemoteHost {
    Ip(DialIp),
    Name(HostName),
}

impl RemoteHost {
    #[must_use]
    pub const fn localhost() -> Self {
        Self::Ip(DialIp(BIND_DEFAULT))
    }

    #[must_use]
    pub fn of_ip(ip: IpAddr) -> Option<Self> {
        DialIp::new(ip).map(Self::Ip)
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.len() > REMOTE_HOST_INPUT_BYTES_MAX {
            return Err(format!(
                "remote host exceeds {REMOTE_HOST_INPUT_BYTES_MAX} bytes"
            ));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("remote host cannot be empty".to_owned());
        }
        if let Some(rest) = trimmed.strip_prefix('[') {
            let inner = rest
                .strip_suffix(']')
                .ok_or_else(|| format!("missing closing bracket in remote host {raw:?}"))?;
            let ip: Ipv6Addr = inner
                .parse()
                .map_err(|_| format!("bracketed remote host {raw:?} is not an IPv6 address"))?;
            return Self::of_ip(IpAddr::V6(ip))
                .ok_or_else(|| format!("remote host {raw:?} cannot be an unspecified address"));
        }
        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            return Self::of_ip(ip)
                .ok_or_else(|| format!("remote host {raw:?} cannot be an unspecified address"));
        }
        HostName::parse(trimmed).map(Self::Name)
    }

    #[must_use]
    pub fn to_api(&self) -> String {
        self.to_string()
    }

    #[must_use]
    pub fn format_endpoint(&self, port: Port) -> String {
        match self {
            Self::Ip(dial) => match dial.ip() {
                IpAddr::V6(ip) => format!("[{ip}]:{port}"),
                IpAddr::V4(ip) => format!("{ip}:{port}"),
            },
            Self::Name(name) => format!("{name}:{port}"),
        }
    }

    #[must_use]
    pub fn format_remote_label(&self, port: Port) -> String {
        if *self == Self::localhost() {
            format!(":{port}")
        } else {
            self.format_endpoint(port)
        }
    }
}

impl FromStr for RemoteHost {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl fmt::Display for RemoteHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ip(ip) => ip.fmt(f),
            Self::Name(name) => name.fmt(f),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BindAddress(IpAddr);

impl BindAddress {
    #[must_use]
    pub const fn localhost() -> Self {
        Self(BIND_DEFAULT)
    }

    #[must_use]
    pub fn of(ip: IpAddr) -> Self {
        Self(ip.to_canonical())
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.len() > BIND_ADDRESS_BYTES_MAX {
            return Err(format!(
                "bind address exceeds {BIND_ADDRESS_BYTES_MAX} bytes"
            ));
        }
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
        Ok(Self::of(ip))
    }

    #[must_use]
    pub const fn ip(self) -> IpAddr {
        self.0
    }

    #[must_use]
    pub fn display_host(self) -> String {
        match self.0 {
            IpAddr::V4(ip) if ip == Ipv4Addr::LOCALHOST || ip.is_unspecified() => {
                "localhost".to_owned()
            }
            IpAddr::V6(ip) if ip.is_unspecified() => "localhost".to_owned(),
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        }
    }

    #[must_use]
    pub fn remote_host(self) -> RemoteHost {
        match self.0.to_canonical() {
            IpAddr::V4(ip) if ip.is_unspecified() => RemoteHost::localhost(),
            IpAddr::V6(ip) if ip.is_unspecified() => {
                RemoteHost::Ip(DialIp(IpAddr::V6(Ipv6Addr::LOCALHOST)))
            }
            ip => RemoteHost::Ip(DialIp(ip)),
        }
    }

    #[must_use]
    pub fn url(self, port: Port) -> ForwardUrl {
        self.format_url(port, UrlScheme::Http, None)
    }

    #[must_use]
    pub fn format_url(self, port: Port, scheme: UrlScheme, path: Option<&UrlPath>) -> ForwardUrl {
        let path = path.map_or("", UrlPath::as_str);
        let rendered = format!("{scheme}://{}:{port}{path}", self.display_host());
        assert!(rendered.starts_with("http://") || rendered.starts_with("https://"));
        ForwardUrl(rendered)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ForwardUrl(String);

impl ForwardUrl {
    #[must_use]
    pub fn as_str(&self) -> &str {
        assert!(self.0.starts_with("http://") || self.0.starts_with("https://"));
        &self.0
    }
}

impl AsRef<str> for ForwardUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ForwardUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BindAddress {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl fmt::Display for BindAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UrlScheme {
    #[default]
    Http,
    Https,
}

impl UrlScheme {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            UrlScheme::Http => "http",
            UrlScheme::Https => "https",
        }
    }
}

impl FromStr for UrlScheme {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.eq_ignore_ascii_case("http") {
            Ok(UrlScheme::Http)
        } else if text.eq_ignore_ascii_case("https") {
            Ok(UrlScheme::Https)
        } else {
            Err(format!("unsupported URL scheme {text:?}"))
        }
    }
}

impl fmt::Display for UrlScheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UrlPath(String);

impl UrlPath {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if !raw.starts_with(['/', '?', '#']) {
            return Err(format!("URL path {raw:?} must start with '/', '?', or '#'"));
        }
        if raw.len() > URL_PATH_BYTES_MAX {
            return Err(format!("URL path exceeds {URL_PATH_BYTES_MAX} bytes"));
        }
        if raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
            return Err("URL path contains whitespace or control characters".to_owned());
        }
        assert!(raw.starts_with(['/', '?', '#']));
        assert!(raw.len() <= URL_PATH_BYTES_MAX);
        Ok(Self(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        assert!(self.0.starts_with(['/', '?', '#']));
        assert!(self.0.len() <= URL_PATH_BYTES_MAX);
        &self.0
    }
}

impl fmt::Display for UrlPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardSpec {
    pub local_port: Option<Port>,
    pub remote_host: RemoteHost,
    pub remote_port: Port,
    pub scheme: UrlScheme,
    pub path: Option<UrlPath>,
}

impl ForwardSpec {
    pub fn parse(input: &str) -> Result<Self, String> {
        if input.len() > FORWARD_SPEC_BYTES_MAX {
            return Err(format!(
                "forward specification exceeds {FORWARD_SPEC_BYTES_MAX} bytes"
            ));
        }
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("enter a port number (e.g. 3000 or 8080:3000)".to_owned());
        }
        if let Some((scheme, rest)) = trimmed.split_once("://") {
            let scheme: UrlScheme = scheme.parse()?;
            let (authority, path) = match rest.find(['/', '?', '#']) {
                Some(index) => (&rest[..index], Some(UrlPath::parse(&rest[index..])?)),
                None => (rest, None),
            };
            let (host, port) = parse_host_port(authority)?;
            return Ok(Self {
                local_port: None,
                remote_host: host,
                remote_port: port,
                scheme,
                path,
            });
        }
        if let Ok(port) = trimmed.parse::<Port>() {
            return Ok(Self {
                local_port: None,
                remote_host: RemoteHost::localhost(),
                remote_port: port,
                scheme: UrlScheme::Http,
                path: None,
            });
        }
        if let Some((left, right)) = trimmed.rsplit_once(':') {
            let remote_port: Port = right.parse()?;
            let left_trimmed = left.trim();
            if !left_trimmed.is_empty() && left_trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
                let local_port: Port = left_trimmed.parse()?;
                return Ok(Self {
                    local_port: Some(local_port),
                    remote_host: RemoteHost::localhost(),
                    remote_port,
                    scheme: UrlScheme::Http,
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
                    scheme: UrlScheme::Http,
                    path: None,
                });
            }
            let remote_host = RemoteHost::parse(left)?;
            return Ok(Self {
                local_port: None,
                remote_host,
                remote_port,
                scheme: UrlScheme::Http,
                path: None,
            });
        }
        Err(format!(
            "cannot read {input:?} as a port (try 3000, 8080:3000, or host:3000)"
        ))
    }

    #[must_use]
    pub fn format_url(&self, bind: BindAddress, local_port: Port) -> ForwardUrl {
        bind.format_url(local_port, self.scheme, self.path.as_ref())
    }
}

fn parse_host_port(authority: &str) -> Result<(RemoteHost, Port), String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| format!("missing closing bracket in {authority:?}"))?;
        let port_text = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("URL {authority:?} must include a port"))?;
        let ip: Ipv6Addr = host
            .parse()
            .map_err(|_| format!("bracketed URL host {authority:?} is not an IPv6 address"))?;
        let remote_host = RemoteHost::of_ip(IpAddr::V6(ip))
            .ok_or_else(|| format!("URL host {authority:?} cannot be an unspecified address"))?;
        return Ok((remote_host, port_text.parse()?));
    }
    let (host, port_text) = authority
        .rsplit_once(':')
        .ok_or_else(|| format!("URL {authority:?} must include a port"))?;
    Ok((RemoteHost::parse(host)?, port_text.parse()?))
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SafeLabel(String);

impl SafeLabel {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("label cannot be empty".to_owned());
        }
        if raw.trim() != raw {
            return Err("label cannot have leading or trailing whitespace".to_owned());
        }
        if raw.len() > PROCESS_NAME_BYTES_MAX {
            return Err(format!("label exceeds {PROCESS_NAME_BYTES_MAX} bytes"));
        }
        if raw.chars().any(char::is_control) {
            return Err("label contains control characters".to_owned());
        }
        assert_ne!(raw, "");
        assert!(raw.len() <= PROCESS_NAME_BYTES_MAX);
        Ok(Self(raw.to_owned()))
    }

    #[must_use]
    pub fn clean(raw: &str) -> Option<Self> {
        let mut cleaned = String::new();
        for ch in raw.chars().take(PROCESS_NAME_SCAN_CHARS_MAX) {
            if ch.is_control() {
                continue;
            }
            if cleaned.is_empty() && ch.is_whitespace() {
                continue;
            }
            if cleaned.len() + ch.len_utf8() > PROCESS_NAME_BYTES_MAX {
                break;
            }
            cleaned.push(ch);
        }
        let trimmed_len = cleaned.trim_end().len();
        cleaned.truncate(trimmed_len);
        if cleaned.is_empty() {
            return None;
        }
        assert_eq!(cleaned.trim(), cleaned);
        assert!(cleaned.len() <= PROCESS_NAME_BYTES_MAX);
        Some(Self(cleaned))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        assert_ne!(self.0, "");
        assert_eq!(self.0.trim(), self.0);
        assert!(self.0.len() <= PROCESS_NAME_BYTES_MAX);
        &self.0
    }
}

impl fmt::Display for SafeLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_port_local_mapping_host_port_and_urls() {
        let plain = ForwardSpec::parse("3000").unwrap();
        assert_eq!(plain.local_port, None);
        assert_eq!(plain.remote_host, RemoteHost::localhost());
        assert_eq!(plain.remote_port.get(), 3000);

        let mapped = ForwardSpec::parse("8080:3000").unwrap();
        assert_eq!(mapped.local_port.map(Port::get), Some(8080));
        assert_eq!(mapped.remote_host, RemoteHost::localhost());
        assert_eq!(mapped.remote_port.get(), 3000);

        let host_port = ForwardSpec::parse("LOCALHOST:5173").unwrap();
        assert_eq!(host_port.local_port, None);
        assert_eq!(host_port.remote_host.to_string(), "localhost");
        assert_eq!(host_port.remote_port.get(), 5173);

        let ipv6 = ForwardSpec::parse("8080:[::1]:5173").unwrap();
        assert_eq!(ipv6.local_port.map(Port::get), Some(8080));
        assert_eq!(
            ipv6.remote_host,
            RemoteHost::of_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)).unwrap()
        );
        assert_eq!(
            ipv6.remote_host.format_remote_label(ipv6.remote_port),
            "[::1]:5173"
        );

        let full = ForwardSpec::parse("9000:10.0.0.2:8000").unwrap();
        assert_eq!(full.local_port.map(Port::get), Some(9000));
        assert_eq!(full.remote_host.to_string(), "10.0.0.2");
        assert_eq!(full.remote_port.get(), 8000);

        let url = ForwardSpec::parse("https://localhost:3000/app?tab=1").unwrap();
        assert_eq!(url.local_port, None);
        assert_eq!(url.remote_host.to_string(), "localhost");
        assert_eq!(url.remote_port.get(), 3000);
        assert_eq!(
            url.format_url(BindAddress::localhost(), Port::new(4000).unwrap())
                .as_str(),
            "https://localhost:4000/app?tab=1"
        );
    }

    #[test]
    fn rejects_invalid_ports_hosts_bind_addresses_and_url_paths() {
        assert!(ForwardSpec::parse("").is_err());
        assert!(ForwardSpec::parse("0").is_err());
        assert!(ForwardSpec::parse("70000").is_err());
        assert!(ForwardSpec::parse("foo:bar:3000").is_err());
        assert!(ForwardSpec::parse("http://localhost/no-port").is_err());
        assert!(ForwardSpec::parse("http://[localhost]:3000").is_err());
        assert!(ForwardSpec::parse("ftp://localhost:21").is_err());
        assert!(ForwardSpec::parse("http://localhost:3000/has space").is_err());
        assert!(ForwardSpec::parse("http://localhost:3000/has\nnewline").is_err());
        let huge_path = format!(
            "http://localhost:3000/{}",
            "a".repeat(URL_PATH_BYTES_MAX + 1)
        );
        assert!(ForwardSpec::parse(&huge_path).is_err());
        assert!(RemoteHost::parse("foo:bar").is_err());
        assert!(RemoteHost::parse("[[127.0.0.1]]").is_err());
        assert!(RemoteHost::parse("host?evil=1").is_err());
        assert!(RemoteHost::parse("user@host").is_err());
        assert!(RemoteHost::parse("[127.0.0.1]").is_err());
        assert!(RemoteHost::parse("0.0.0.0").is_err());
        assert!(RemoteHost::parse("::").is_err());
        assert!(RemoteHost::parse("[::]").is_err());
        assert!(RemoteHost::of_ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED)).is_none());
        assert!(RemoteHost::of_ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED)).is_none());
        assert!(ForwardSpec::parse("http://0.0.0.0:3000").is_err());
        assert!(ForwardSpec::parse("http://[::]:3000").is_err());
        assert!(HostName::parse("127.0.0.1").is_err());
        assert!(HostName::parse("::1").is_err());
        assert_eq!(
            RemoteHost::parse("::ffff:127.0.0.1").unwrap(),
            RemoteHost::localhost()
        );
        assert_eq!(
            RemoteHost::parse("0:0:0:0:0:0:0:1").unwrap(),
            RemoteHost::parse("::1").unwrap()
        );
        assert_eq!(
            RemoteHost::parse("LOCALHOST").unwrap(),
            RemoteHost::parse("localhost").unwrap()
        );
        assert!(BindAddress::parse("").is_err());
        assert!(BindAddress::parse("   ").is_err());
        assert!(BindAddress::parse("not-an-ip").is_err());
        assert_eq!(
            BindAddress::parse("::ffff:127.0.0.1").unwrap(),
            BindAddress::localhost()
        );
        assert_eq!(
            BindAddress::parse("*").unwrap().ip(),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        );
        assert_eq!(
            BindAddress::parse("::").unwrap().remote_host(),
            RemoteHost::of_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)).unwrap()
        );
        assert_eq!(
            BindAddress::parse("10.0.0.5").unwrap().remote_host(),
            RemoteHost::parse("10.0.0.5").unwrap()
        );
        assert_eq!(
            BindAddress::parse("127.0.0.2").unwrap().remote_host(),
            RemoteHost::parse("127.0.0.2").unwrap()
        );
        assert_eq!(
            BindAddress::parse("127.0.0.2").unwrap().display_host(),
            "127.0.0.2"
        );
        assert_eq!(BindAddress::parse("::1").unwrap().display_host(), "[::1]");
        assert_eq!(
            BindAddress::parse("127.0.0.1").unwrap().display_host(),
            "localhost"
        );
        assert_eq!(
            BindAddress::parse("0.0.0.0").unwrap().display_host(),
            "localhost"
        );
        assert_eq!(
            BindAddress::parse("::").unwrap().display_host(),
            "localhost"
        );
    }

    #[test]
    fn bounds_process_name_scan_and_parses_from_str_wrappers() {
        assert_eq!(
            "localhost".parse::<BindAddress>().unwrap(),
            BindAddress::localhost()
        );
        assert_eq!(
            "10.0.0.2".parse::<RemoteHost>().unwrap().to_string(),
            "10.0.0.2"
        );
        assert!(UrlPath::parse("no-leading-slash").is_err());
        assert_eq!(UrlPath::parse("/app?x=1").unwrap().as_str(), "/app?x=1");

        let control_flood = format!("{}node", "\x01".repeat(PROCESS_NAME_SCAN_CHARS_MAX + 10));
        assert_eq!(SafeLabel::clean(&control_flood), None);
        assert_eq!(
            SafeLabel::clean("  node\x1b[31m  ")
                .as_ref()
                .map(SafeLabel::as_str),
            Some("node[31m")
        );
        assert_eq!(SafeLabel::parse("node").unwrap().as_str(), "node");
        assert!(SafeLabel::parse("").is_err());
        assert!(SafeLabel::parse(" node").is_err());
        assert!(SafeLabel::parse("node\x1b[31m").is_err());
        assert!(SafeLabel::parse(&"a".repeat(PROCESS_NAME_BYTES_MAX + 1)).is_err());
        assert!(ForwardId::of_api(0).is_err());
        assert_eq!(ForwardId::of_api(7).unwrap().get(), 7);
    }

    #[test]
    fn rejects_over_length_remote_host_bind_address_and_forward_spec() {
        let long_host = format!("[{}]", "a".repeat(REMOTE_HOST_INPUT_BYTES_MAX));
        assert!(RemoteHost::parse(&long_host).is_err());

        let long_bind = format!("{}127.0.0.1", " ".repeat(BIND_ADDRESS_BYTES_MAX));
        assert!(BindAddress::parse(&long_bind).is_err());

        let long_spec = format!(
            "http://localhost:3000/{}",
            "a".repeat(FORWARD_SPEC_BYTES_MAX)
        );
        assert!(ForwardSpec::parse(&long_spec).is_err());
    }

    #[test]
    fn safe_label_clean_preserves_parse_invariant_across_controls_and_truncation() {
        let truncated_at_space = format!("{} extra", "a".repeat(PROCESS_NAME_BYTES_MAX - 1));
        let cleaned = SafeLabel::clean(&truncated_at_space).expect("non-empty cleaned label");
        assert_eq!(cleaned.as_str(), "a".repeat(PROCESS_NAME_BYTES_MAX - 1));
        assert_eq!(SafeLabel::parse(cleaned.as_str()), Ok(cleaned));

        for sample in ["\x01  node", "node  \x01", "\x01  node  \x02"] {
            let cleaned = SafeLabel::clean(sample).expect("non-empty cleaned label");
            assert_eq!(cleaned.as_str(), "node");
            assert_eq!(SafeLabel::parse(cleaned.as_str()), Ok(cleaned));
        }

        assert_eq!(SafeLabel::clean("\x01   \t\x02"), None);
    }

    #[test]
    fn rejects_invalid_numeric_local_ports_and_numeric_host_shorthands() {
        assert!(ForwardSpec::parse("0:3000").is_err());
        assert!(ForwardSpec::parse("70000:3000").is_err());
        assert!(ForwardSpec::parse("0:127.0.0.1:3000").is_err());
        for numeric in ["0", "0.", "0.0", "127.1", "2130706433", "0x0", "0x7f000001"] {
            assert!(
                RemoteHost::parse(numeric).is_err(),
                "{numeric:?} must be rejected as a numeric shorthand"
            );
        }
        assert_eq!(RemoteHost::parse("web-1").unwrap().to_string(), "web-1");
        assert_eq!(
            RemoteHost::parse("service.1").unwrap().to_string(),
            "service.1"
        );
    }
}
