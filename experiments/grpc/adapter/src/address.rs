//! GRPC-D-02 dial addresses: `host:port`, `grpc://host:port` or `grpcs://host:port`,
//! each with an explicit port and nothing else.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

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
    /// A DNS name. This prototype never resolves one.
    Dns(String),
}

/// A source `location` read as a dial address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialAddress {
    scheme: Option<Scheme>,
    host: Host,
    port: u16,
    text: String,
}

impl DialAddress {
    pub(crate) fn parse(location: &str) -> Result<Self, String> {
        // One spelling per meaning: other schemes and other cases are not dial addresses.
        let (scheme, rest) = if let Some(rest) = location.strip_prefix("grpc://") {
            (Some(Scheme::Plaintext), rest)
        } else if let Some(rest) = location.strip_prefix("grpcs://") {
            (Some(Scheme::Tls), rest)
        } else if location.contains("://") {
            return Err("only the grpc:// and grpcs:// scheme spellings are defined".into());
        } else {
            (None, location)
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
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("{port:?} is not a port number"));
        }
        let port = port
            .parse()
            .map_err(|_| format!("{port:?} is not a port number"))?;
        Ok(Self {
            scheme,
            host,
            port,
            text: location.to_owned(),
        })
    }
    /// The explicit scheme. `None` is a bare `host:port`, which makes no security claim.
    pub fn scheme(&self) -> Option<Scheme> {
        self.scheme
    }
    /// The host.
    pub fn host(&self) -> &Host {
        &self.host
    }
    /// The explicit port.
    pub fn port(&self) -> u16 {
        self.port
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
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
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
