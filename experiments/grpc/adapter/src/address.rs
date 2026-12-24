//! GRPC-D-02 dial addresses: `host:port`, `grpc://host:port` or `grpcs://host:port`,
//! each with an explicit port and nothing else.
use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};

/// Transport security an explicit scheme supplies (GRPC-P-02).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    /// `grpc://`: plaintext.
    Plaintext,
    /// `grpcs://`: TLS.
    Tls,
}

/// The host of a dial address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    /// An IPv4 literal or a bracketed IPv6 literal.
    Ip(IpAddr),
    /// A DNS name, looked up only when the RPC is dispatched.
    Dns(String),
}

/// One recipient: a host and a port, written `host:port`. A DNS name and an address it
/// resolves to are different destinations. Names compare without regard to ASCII case.
#[derive(Clone, Debug)]
pub struct Destination {
    host: Host,
    port: u16,
}

impl Destination {
    pub(crate) fn named(host: &str, port: u16) -> Result<Self, String> {
        host_name(host).map(|host| Self { host, port })
    }
    /// The host.
    pub fn host(&self) -> &Host {
        &self.host
    }
    /// The port.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl PartialEq for Destination {
    fn eq(&self, other: &Self) -> bool {
        self.port == other.port
            && match (&self.host, &other.host) {
                (Host::Dns(a), Host::Dns(b)) => a.eq_ignore_ascii_case(b),
                (a, b) => a == b,
            }
    }
}
impl Eq for Destination {}

impl From<SocketAddr> for Destination {
    fn from(address: SocketAddr) -> Self {
        Self {
            host: Host::Ip(address.ip()),
            port: address.port(),
        }
    }
}

impl fmt::Display for Destination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.host {
            Host::Ip(ip) => SocketAddr::new(*ip, self.port).fmt(f),
            Host::Dns(name) => write!(f, "{name}:{}", self.port),
        }
    }
}

/// A source `location` read as a dial address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialAddress {
    scheme: Option<Scheme>,
    destination: Destination,
    text: String,
}

impl DialAddress {
    /// Read one of the three port-explicit forms (GRPC-D-02), or say why it is none.
    pub fn parse(location: &str) -> Result<Self, String> {
        let (scheme, rest) = match location.split_once("://") {
            None => (None, location),
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("grpc") => {
                (Some(Scheme::Plaintext), rest)
            }
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("grpcs") => {
                (Some(Scheme::Tls), rest)
            }
            Some(_) => return Err("the scheme can only be grpc or grpcs".into()),
        };
        if let Some(found) = rest.chars().find(|c| matches!(c, '/' | '?' | '#' | '@')) {
            return Err(format!(
                "a dial address has no path, query, fragment or userinfo (found {found:?})"
            ));
        }
        let (host, port) = if let Some(bracketed) = rest.strip_prefix('[') {
            let (literal, after) = bracketed
                .split_once(']')
                .ok_or("unterminated IPv6 literal")?;
            let port = after
                .strip_prefix(':')
                .ok_or("an explicit port is required")?;
            let ip: Ipv6Addr = literal
                .parse()
                .map_err(|_| format!("{literal:?} is not an IPv6 literal"))?;
            (Host::Ip(IpAddr::V6(ip)), port)
        } else {
            let (host, port) = rest
                .rsplit_once(':')
                .ok_or("an explicit port is required")?;
            if host.contains(':') {
                return Err("an IPv6 literal must be bracketed".into());
            }
            (host_name(host)?, port)
        };
        // One to five digits. A sign is no digit, though the number parser takes one.
        let port = Some(port)
            .filter(|port| port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|port| port.parse().ok())
            .filter(|port| *port != 0)
            .ok_or_else(|| format!("{port:?} is not a port from 1 to 65535"))?;
        Ok(Self {
            scheme,
            destination: Destination { host, port },
            text: location.to_owned(),
        })
    }
    /// The explicit scheme. `None` is a bare `host:port`, which makes no security claim.
    pub fn scheme(&self) -> Option<Scheme> {
        self.scheme
    }
    /// The host.
    pub fn host(&self) -> &Host {
        &self.destination.host
    }
    /// The explicit port.
    pub fn port(&self) -> u16 {
        self.destination.port
    }
    /// The host and port without the scheme.
    pub fn destination(&self) -> &Destination {
        &self.destination
    }
    /// The location exactly as the source carries it.
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

fn host_name(host: &str) -> Result<Host, String> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(Host::Ip(IpAddr::V4(ip)));
    }
    let label = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && l.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    if host.len() <= 253 && host.split('.').all(label) {
        Ok(Host::Dns(host.to_owned()))
    } else {
        Err(format!(
            "{host:?} is not a DNS name, IPv4 literal or bracketed IPv6 literal"
        ))
    }
}
