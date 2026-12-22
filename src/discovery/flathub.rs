use reqwest::Url;
use serde::{Deserialize, Serialize};

use super::http::{
    METADATA_TIMEOUT, check_status, display_text, network_error, optional_text, read_body,
    search_term, validate_url,
};
use super::{DiscoveryClient, DiscoveryError, FlathubApp, Result, temporary_download};

const HOST: &str = "flathub.org";
const SEARCH_ENDPOINT: &str = "https://flathub.org/api/v2/search";
const BODY_LIMIT: u64 = 1024 * 1024;
const RESULT_LIMIT: usize = 25;

impl DiscoveryClient {
    pub async fn download_flathub_ref(&self, id: &str) -> Result<tempfile::NamedTempFile> {
        use crate::package::{PackageFormat, flatpak};
        use std::io::Write;
        if !flatpak::valid_id(id) {
            return Err(DiscoveryError::InvalidInput(
                "Invalid Flathub application ID",
            ));
        }
        const DOWNLOAD_HOST: &str = "dl.flathub.org";
        let url = Url::parse(&format!(
            "https://{DOWNLOAD_HOST}/repo/appstream/{id}.flatpakref"
        ))
        .map_err(|_| DiscoveryError::InvalidInput("Invalid Flathub application ID"))?;
        tokio::time::timeout(METADATA_TIMEOUT, async {
            let response = self.get(url, &[DOWNLOAD_HOST], "*/*").await?;
            let contents = read_body(response, 64 * 1024).await?;
            let mut file = temporary_download("flathub-", ".flatpakref")?;
            file.write_all(&contents)?;
            let review = flatpak::read(file.path(), PackageFormat::FlatpakRef)
                .map_err(|_| DiscoveryError::InvalidResponse)?;
            if review.metadata.name.as_deref() != Some(id)
                || !review
                    .metadata
                    .extra
                    .iter()
                    .any(|(key, url)| key == "Repository" && url == "https://dl.flathub.org/repo/")
            {
                return Err(DiscoveryError::InvalidResponse);
            }
            Ok(file)
        })
        .await
        .map_err(|_| DiscoveryError::Timeout)?
    }

    pub async fn search_flathub(&self, query: &str) -> Result<Vec<FlathubApp>> {
        let query = search_term(query, 1)?;
        let url = Url::parse(SEARCH_ENDPOINT).expect("fixed Flathub search URL");
        validate_url(&url, &[HOST])?;
        tokio::time::timeout(METADATA_TIMEOUT, async {
            // This fixed POST endpoint must return directly; do not resend the
            // search terms to a redirect destination.
            let response = self
                .http
                .post(url)
                .header(reqwest::header::ACCEPT, "application/json")
                .json(&SearchRequest {
                    query,
                    hits_per_page: RESULT_LIMIT,
                })
                .send()
                .await
                .map_err(network_error)?;
            parse_search(&read_body(check_status(response)?, BODY_LIMIT).await?)
        })
        .await
        .map_err(|_| DiscoveryError::Timeout)?
    }
}

#[derive(Serialize)]
struct SearchRequest<'a> {
    query: &'a str,
    hits_per_page: usize,
}

#[derive(Deserialize)]
struct SearchResponse {
    hits: Vec<Hit>,
}

#[derive(Deserialize)]
struct Hit {
    app_id: String,
    name: Option<String>,
    summary: Option<String>,
}

fn parse_search(body: &[u8]) -> Result<Vec<FlathubApp>> {
    let raw: SearchResponse =
        serde_json::from_slice(body).map_err(|_| DiscoveryError::InvalidResponse)?;
    Ok(raw
        .hits
        .into_iter()
        .filter(|hit| valid_app_id(&hit.app_id))
        .take(RESULT_LIMIT)
        .map(|hit| FlathubApp {
            page_url: format!("https://{HOST}/apps/{}", hit.app_id),
            name: hit
                .name
                .as_deref()
                .map(|name| display_text(name, 128))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| hit.app_id.clone()),
            app_id: hit.app_id,
            summary: optional_text(hit.summary, 300),
        })
        .collect())
}

fn valid_app_id(value: &str) -> bool {
    value.len() <= 255
        && value.split('.').count() >= 3
        && value.split('.').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(|ch| ch.is_ascii_alphabetic() || *ch == b'_')
                && part
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || b"_-".contains(&ch))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flathub_hits_without_using_provider_urls() {
        let apps = parse_search(include_bytes!("fixtures/flathub-search.json")).unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].name, "Krita");
        assert_eq!(
            apps[0].summary.as_deref(),
            Some("Digital Painting, Creative Freedom")
        );
        assert_eq!(apps[0].page_url, "https://flathub.org/apps/org.kde.krita");
        assert_eq!(apps[1].name, "org.example.Unknown");
        assert_eq!(apps[1].summary, None);
    }

    #[test]
    fn caps_results_independently_of_provider_pagination() {
        let hit = serde_json::json!({"app_id":"org.example.App"});
        let body =
            serde_json::to_vec(&serde_json::json!({"hits": vec![hit; RESULT_LIMIT + 1]})).unwrap();
        assert_eq!(parse_search(&body).unwrap().len(), RESULT_LIMIT);
    }
}
