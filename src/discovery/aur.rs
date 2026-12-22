use reqwest::Url;
use serde::Deserialize;

use super::http::{
    METADATA_TIMEOUT, display_text, is_bidi_control, optional_text, read_body, search_term,
};
use super::{AurPackage, DiscoveryClient, DiscoveryError, Result};

const HOST: &str = "aur.archlinux.org";
const SEARCH_ENDPOINT: &str = "https://aur.archlinux.org/rpc/v5/search";
const PREVIEW_ENDPOINT: &str = "https://aur.archlinux.org/cgit/aur.git/plain/PKGBUILD";
const SEARCH_BODY_LIMIT: u64 = 2 * 1024 * 1024;
const PREVIEW_BODY_LIMIT: u64 = 128 * 1024;
const RESULT_LIMIT: usize = 30;

impl DiscoveryClient {
    /// Fetch AUR metadata only, without running local or remote helpers.
    pub async fn search_aur(&self, query: &str) -> Result<Vec<AurPackage>> {
        let query = search_term(query, 2)?;
        let mut url = Url::parse(SEARCH_ENDPOINT).expect("fixed AUR search URL");
        url.query_pairs_mut()
            .append_pair("arg", query)
            .append_pair("by", "name-desc");
        tokio::time::timeout(METADATA_TIMEOUT, async {
            let response = self.get(url, &[HOST], "application/json").await?;
            parse_search(&read_body(response, SEARCH_BODY_LIMIT).await?)
        })
        .await
        .map_err(|_| DiscoveryError::Timeout)?
    }

    /// Best-effort, read-only preview of the current PKGBUILD for the package
    /// base. This may differ from the search result version; reviewing it is
    /// neither a sandbox nor proof of safety. Never execute it here.
    pub async fn preview_aur_pkgbuild(&self, package: &AurPackage) -> Result<String> {
        if !valid_package_name(&package.package_base) {
            return Err(DiscoveryError::InvalidInput("Invalid AUR package base"));
        }
        let mut url = Url::parse(PREVIEW_ENDPOINT).expect("fixed AUR preview URL");
        url.query_pairs_mut()
            .append_pair("h", &package.package_base);
        tokio::time::timeout(METADATA_TIMEOUT, async {
            let response = self.get(url, &[HOST], "text/plain").await?;
            let plain_text = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(';').next())
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/plain"));
            if !plain_text {
                return Err(DiscoveryError::InvalidResponse);
            }
            render_preview(&read_body(response, PREVIEW_BODY_LIMIT).await?)
        })
        .await
        .map_err(|_| DiscoveryError::Timeout)?
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(rename = "type")]
    kind: String,
    version: u64,
    results: Vec<Record>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Record {
    name: String,
    package_base: String,
    version: String,
    description: Option<String>,
    maintainer: Option<String>,
    num_votes: u64,
    out_of_date: Option<u64>,
}

fn parse_search(body: &[u8]) -> Result<Vec<AurPackage>> {
    let raw: SearchResponse =
        serde_json::from_slice(body).map_err(|_| DiscoveryError::InvalidResponse)?;
    if raw.kind != "search" || raw.version != 5 {
        return Err(DiscoveryError::InvalidResponse);
    }
    Ok(raw
        .results
        .into_iter()
        .filter(|item| valid_package_name(&item.name) && valid_package_name(&item.package_base))
        .take(RESULT_LIMIT)
        .map(|item| AurPackage {
            page_url: format!("https://{HOST}/packages/{}", item.name),
            name: item.name,
            package_base: item.package_base,
            version: display_text(&item.version, 128),
            description: optional_text(item.description, 300),
            maintainer: optional_text(item.maintainer, 128),
            votes: item.num_votes,
            out_of_date: item.out_of_date.is_some(),
        })
        .collect())
}

fn valid_package_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !value.starts_with(['.', '-'])
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"@._+-".contains(&ch))
}

fn render_preview(body: &[u8]) -> Result<String> {
    use std::fmt::Write as _;

    let text = std::str::from_utf8(body).map_err(|_| DiscoveryError::InvalidResponse)?;
    if text.trim().is_empty() {
        return Err(DiscoveryError::InvalidResponse);
    }
    let mut preview = String::with_capacity(text.len());
    for ch in text.replace("\r\n", "\n").chars() {
        if ch != '\n' && ch != '\t' && (ch.is_control() || is_bidi_control(ch)) {
            // Expose invisible characters rather than silently removing them.
            let _ = write!(preview, "\\u{{{:x}}}", ch as u32);
        } else {
            preview.push(ch);
        }
    }
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v5_search_and_filters_invalid_package_names() {
        let results = parse_search(include_bytes!("fixtures/aur-search.json")).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "example-editor-bin");
        assert_eq!(results[0].package_base, "example-editor");
        assert_eq!(results[0].version, "1.2.3-1");
        assert_eq!(
            results[0].description.as_deref(),
            Some("A community package")
        );
        assert_eq!(results[0].maintainer, None);
        assert_eq!(results[0].votes, 17);
        assert!(results[0].out_of_date);
        assert_eq!(
            results[0].page_url,
            "https://aur.archlinux.org/packages/example-editor-bin"
        );
    }

    #[test]
    fn pkgbuild_preview_renders_bidi_and_controls_as_visible_escapes() {
        assert_eq!(
            render_preview(b"pkgname=test\r\n# \xe2\x80\xae\x00\n").unwrap(),
            "pkgname=test\n# \\u{202e}\\u{0}\n"
        );
        assert!(render_preview(b"\xff").is_err());
    }
}
