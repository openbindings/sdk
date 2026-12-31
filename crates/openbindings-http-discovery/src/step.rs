//! Internal bridge for the two checked discovery transports.
use crate::{MAX_REDIRECTS, admit_redirect};
use url::Url;

/// Inputs known before receiving a hop. The host owns I/O and cleanup.
#[derive(Debug)]
pub struct Hop {
    pub individual_hops: bool,
    pub allow_http: bool,
    pub followed: usize,
    pub well_known: bool,
}

pub(crate) enum Action {
    Body,
    Absent,
    Gated,
    HttpStatus,
    Follow(Url),
}

pub(crate) enum Refusal {
    InvalidResponse,
    ResponsePolicy,
    Unfollowed,
    Limit,
    Destination,
}

pub(crate) enum Resolution<'a> {
    Portable,
    // The same WHATWG URL implementation used for dispatch resolved Location.
    Fetch(Option<&'a str>),
}

impl Hop {
    pub(crate) fn inspect(
        &self,
        current: &Url,
        observed: Option<&str>,
        status: u16,
        location: Option<&[u8]>,
        resolution: Resolution<'_>,
    ) -> Result<Action, Refusal> {
        if let Some(observed) = observed {
            let url = Url::parse(observed).map_err(|_| Refusal::InvalidResponse)?;
            if admit_redirect(current, &url, self.allow_http).is_err()
                || (self.individual_hops && &url != current)
            {
                return Err(Refusal::ResponsePolicy);
            }
        }
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(location) = location
        {
            if !self.individual_hops {
                return Err(Refusal::Unfollowed);
            }
            if self.followed >= MAX_REDIRECTS {
                return Err(Refusal::Limit);
            }
            if !location.iter().all(u8::is_ascii_graphic) || location.contains(&b'\\') {
                return Err(Refusal::Destination);
            }
            let mut next = match resolution {
                Resolution::Portable => std::str::from_utf8(location)
                    .ok()
                    .filter(|text| fluent_uri::UriRef::parse(*text).is_ok())
                    .and_then(|text| current.join(text).ok()),
                Resolution::Fetch(resolved) => resolved.and_then(|text| Url::parse(text).ok()),
            }
            .ok_or(Refusal::Destination)?;
            admit_redirect(current, &next, self.allow_http).map_err(|_| Refusal::Destination)?;
            next.set_fragment(None);
            return Ok(Action::Follow(next));
        }
        Ok(match status {
            200 => Action::Body,
            404 if self.well_known => Action::Absent,
            401 | 403 => Action::Gated,
            _ => Action::HttpStatus,
        })
    }

    /// Adapt visible Fetch observations for the private WebAssembly bridge.
    pub fn fetch(
        &self,
        current: &str,
        observed: Option<&str>,
        redirected: bool,
        status: u16,
        location: Option<&str>,
        resolved: Option<&str>,
    ) -> impl serde::Serialize {
        #[derive(serde::Serialize)]
        #[serde(tag = "action", rename_all = "kebab-case")]
        enum Step<'a> {
            Body,
            Absent,
            Gated,
            HttpStatus,
            Follow {
                url: &'a str,
            },
            Refuse {
                message: &'static str,
                verified: bool,
            },
        }

        let decision = if self.individual_hops && redirected {
            Err(Refusal::ResponsePolicy)
        } else if let Ok(current) = Url::parse(current) {
            self.inspect(
                &current,
                observed,
                status,
                location.map(str::as_bytes),
                Resolution::Fetch(resolved),
            )
        } else {
            Err(Refusal::InvalidResponse)
        };
        match decision {
            Ok(Action::Body) => Step::Body,
            Ok(Action::Absent) => Step::Absent,
            Ok(Action::Gated) => Step::Gated,
            Ok(Action::HttpStatus) => Step::HttpStatus,
            // Dispatch exactly the host's serialized URL, including its path spelling.
            Ok(Action::Follow(_)) => Step::Follow {
                url: resolved.expect("Fetch supplied a resolved URL"),
            },
            Err(reason) => Step::Refuse {
                verified: !matches!(reason, Refusal::InvalidResponse | Refusal::ResponsePolicy),
                message: match reason {
                    Refusal::InvalidResponse | Refusal::ResponsePolicy if self.individual_hops => {
                        "Transport response URL violates the hop contract or destination policy."
                    }
                    Refusal::InvalidResponse => {
                        "Final response URL cannot establish discovery policy."
                    }
                    Refusal::ResponsePolicy => {
                        "Final response URL violates discovery destination or downgrade policy."
                    }
                    Refusal::Unfollowed => "Host did not follow the observed redirect Location.",
                    Refusal::Limit | Refusal::Destination => {
                        "Redirect destination or redirect limit refused."
                    }
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_hops_share_admission_and_keep_transport_resolution() {
        let mut hop = Hop {
            individual_hops: true,
            allow_http: true,
            followed: 0,
            well_known: true,
        };
        let current = Url::parse("https://example.test/start").unwrap();
        let raw = b"/document%ZZ";
        let fetched = Resolution::Fetch(Some("https://example.test/document%ZZ"));
        assert!(matches!(
            hop.inspect(&current, None, 302, Some(raw), Resolution::Portable),
            Err(Refusal::Destination)
        ));
        assert!(matches!(
            hop.inspect(&current, None, 302, Some(raw), fetched),
            Ok(Action::Follow(next)) if next.path() == "/document%ZZ"
        ));
        for mode in [
            Resolution::Portable,
            Resolution::Fetch(Some("http://127.0.0.1/")),
        ] {
            assert!(matches!(
                hop.inspect(&current, None, 308, Some(b"http://127.0.0.1/"), mode),
                Err(Refusal::Destination)
            ));
        }
        hop.followed = MAX_REDIRECTS;
        for mode in [
            Resolution::Portable,
            Resolution::Fetch(Some("https://example.test/end")),
        ] {
            assert!(matches!(
                hop.inspect(&current, None, 307, Some(b"/end"), mode),
                Err(Refusal::Limit)
            ));
        }
    }
}
