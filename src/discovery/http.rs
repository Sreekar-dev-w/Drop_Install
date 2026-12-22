use std::time::Duration;

use reqwest::header::LOCATION;
use reqwest::{Response, StatusCode, Url};

use super::{DiscoveryClient, DiscoveryError, Result};

pub(super) const METADATA_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REDIRECTS: usize = 4;

impl DiscoveryClient {
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(10))
            .user_agent(concat!("DropInstall/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(network_error)?;
        Ok(Self { http })
    }

    /// Every GET hop is validated before issuing it. The caller must wrap
    /// this and consumption of the response in a single operation timeout.
    pub(super) async fn get(
        &self,
        mut url: Url,
        allowed_hosts: &[&str],
        accept: &'static str,
    ) -> Result<Response> {
        validate_url(&url, allowed_hosts)?;
        for redirects in 0..=MAX_REDIRECTS {
            let response = self
                .http
                .get(url.clone())
                .header(reqwest::header::ACCEPT, accept)
                .send()
                .await
                .map_err(network_error)?;
            if !is_redirect(response.status()) {
                return check_status(response);
            }
            if redirects == MAX_REDIRECTS {
                break;
            }
            let location = redirect_location(response.headers())?;
            url = redirect_target(&url, location, allowed_hosts)?;
        }
        Err(DiscoveryError::InvalidResponse)
    }
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn redirect_location(headers: &reqwest::header::HeaderMap) -> Result<&str> {
    let mut locations = headers.get_all(LOCATION).into_iter();
    let location = locations
        .next()
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty())
        .ok_or(DiscoveryError::InvalidResponse)?;
    if locations.next().is_some() {
        return Err(DiscoveryError::InvalidResponse);
    }
    Ok(location)
}

fn redirect_target(previous: &Url, location: &str, allowed_hosts: &[&str]) -> Result<Url> {
    let target = previous
        .join(location)
        .map_err(|_| DiscoveryError::InvalidResponse)?;
    validate_url(&target, allowed_hosts)?;
    Ok(target)
}

pub(super) fn check_status(response: Response) -> Result<Response> {
    require_ok(response.status())?;
    Ok(response)
}

fn require_ok(status: StatusCode) -> Result<()> {
    // No discovery request asks for a range or an accepted-but-pending result.
    if status == StatusCode::OK {
        Ok(())
    } else {
        Err(DiscoveryError::Status(status))
    }
}

pub(super) fn validate_url(url: &Url, allowed_hosts: &[&str]) -> Result<()> {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !url
            .host_str()
            .is_some_and(|host| allowed_hosts.contains(&host))
    {
        return Err(DiscoveryError::InvalidInput(
            "Expected an HTTPS URL on an allowed provider host",
        ));
    }
    Ok(())
}

pub(super) fn network_error(error: reqwest::Error) -> DiscoveryError {
    if error.is_timeout() {
        DiscoveryError::Timeout
    } else {
        // URLs may contain search terms or temporary CDN access tokens.
        DiscoveryError::Network(error.without_url())
    }
}

pub(super) fn check_length(response: &Response, limit: u64) -> Result<()> {
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Err(DiscoveryError::BodyTooLarge { limit });
    }
    Ok(())
}

pub(super) fn add_length(total: u64, chunk: usize, limit: u64) -> Result<u64> {
    total
        .checked_add(chunk as u64)
        .filter(|&size| size <= limit)
        .ok_or(DiscoveryError::BodyTooLarge { limit })
}

pub(super) async fn read_body(mut response: Response, limit: u64) -> Result<Vec<u8>> {
    check_length(&response, limit)?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        add_length(body.len() as u64, chunk.len(), limit)?;
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(super) fn search_term(query: &str, minimum: usize) -> Result<&str> {
    let query = query.trim();
    if query.len() > 200 || query.chars().count() < minimum || query.chars().any(char::is_control) {
        return Err(DiscoveryError::InvalidInput(
            "Invalid search term length or characters",
        ));
    }
    Ok(query)
}

// These fields are plain text, not markup. Hide controls that can disrupt
// layout or reverse the apparent order of neighboring metadata.
pub(super) fn display_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_control() || is_bidi_control(ch) {
                ' '
            } else {
                ch
            }
        })
        .take(limit)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(super) fn optional_text(value: Option<String>, limit: usize) -> Option<String> {
    value
        .map(|value| display_text(&value, limit))
        .filter(|value| !value.is_empty())
}

pub(super) fn is_bidi_control(ch: char) -> bool {
    matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_host_lookalikes_and_insecure_authorities() {
        let allowed = ["github.com", "release-assets.githubusercontent.com"];
        for value in [
            "http://github.com/owner/project",
            "https://github.com.example.org/owner/project",
            "https://notgithub.com/owner/project",
            "https://a.github.com/owner/project",
            "https://github.com./owner/project",
            "https://github.com@evil.test/owner/project",
            "https://user:password@github.com/owner/project",
            "https://github.com:444/owner/project",
            "https://github.com/owner/project#fragment",
            "https://release-assets.githubusercontent.com.evil.test/path",
            "https://evilrelease-assets.githubusercontent.com/path",
        ] {
            assert!(
                validate_url(&Url::parse(value).unwrap(), &allowed).is_err(),
                "{value}"
            );
        }
        for value in [
            "https://github.com:443/owner/project",
            "https://release-assets.githubusercontent.com/path?token=temporary",
        ] {
            assert!(
                validate_url(&Url::parse(value).unwrap(), &allowed).is_ok(),
                "{value}"
            );
        }
    }

    #[test]
    fn redirect_targets_remain_within_the_request_allowlist() {
        let start = Url::parse("https://github.com/owner/project").unwrap();
        let allowed = ["github.com", "release-assets.githubusercontent.com"];
        assert_eq!(
            redirect_target(&start, "/new/project", &allowed)
                .unwrap()
                .host_str(),
            Some("github.com")
        );
        assert!(
            redirect_target(
                &start,
                "//release-assets.githubusercontent.com/download",
                &allowed
            )
            .is_ok()
        );
        for location in [
            "//release-assets.githubusercontent.com.evil.test/download",
            "http://release-assets.githubusercontent.com/download",
            "//api.github.com/repos/owner/project",
        ] {
            assert!(
                redirect_target(&start, location, &allowed).is_err(),
                "{location}"
            );
        }
    }

    #[test]
    fn rejects_non_redirect_statuses_and_ambiguous_locations() {
        use reqwest::header::{HeaderMap, HeaderValue};

        for status in [301, 302, 303, 307, 308] {
            assert!(is_redirect(StatusCode::from_u16(status).unwrap()));
        }
        assert!(require_ok(StatusCode::OK).is_ok());
        for status in [202, 204, 206, 300, 304] {
            let status = StatusCode::from_u16(status).unwrap();
            assert!(!is_redirect(status));
            assert!(require_ok(status).is_err());
        }

        let mut headers = HeaderMap::new();
        assert!(redirect_location(&headers).is_err());
        headers.insert(LOCATION, HeaderValue::from_static(""));
        assert!(redirect_location(&headers).is_err());
        headers.insert(LOCATION, HeaderValue::from_static("/one"));
        assert_eq!(redirect_location(&headers).unwrap(), "/one");
        headers.append(LOCATION, HeaderValue::from_static("/two"));
        assert!(redirect_location(&headers).is_err());
    }

    #[test]
    fn body_limit_includes_all_chunks_and_checks_overflow() {
        assert_eq!(add_length(5, 5, 10).unwrap(), 10);
        assert!(add_length(5, 6, 10).is_err());
        assert!(add_length(u64::MAX, 1, u64::MAX).is_err());
    }

    #[test]
    fn metadata_sanitizes_controls_and_limits_characters() {
        assert_eq!(display_text("hi\0\u{202e}x", 20), "hi  x");
        assert_eq!(display_text("Καλημέρα", 3), "Καλ");
    }
}
