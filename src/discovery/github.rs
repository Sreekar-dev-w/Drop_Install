use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;

use super::http::{
    METADATA_TIMEOUT, add_length, check_length, display_text, network_error, optional_text,
    read_body, validate_url,
};
use super::{
    DiscoveryClient, DiscoveryError, GitHubAsset, GitHubRelease, Result, temporary_download,
};

const HOST: &str = "github.com";
const API_HOST: &str = "api.github.com";
const ACCEPT_API: &str = "application/vnd.github+json";
const DOWNLOAD_HOSTS: &[&str] = &[
    HOST,
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
    "github-releases.githubusercontent.com",
];
const RELEASE_LIMIT: usize = 10;
const ASSETS_PER_RELEASE_LIMIT: usize = 20;
const RELEASE_BODY_LIMIT: u64 = 4 * 1024 * 1024;
const DOWNLOAD_LIMIT: u64 = 1024 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);

impl DiscoveryClient {
    /// Find public repository candidates. A match is not proof that the
    /// repository is the application's publisher or that it ships Linux files.
    pub async fn github_repositories(&self, query: &str) -> Result<Vec<String>> {
        let query = super::http::search_term(query, 1)?;
        let query: String = query
            .chars()
            .filter(|ch| ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.'))
            .collect();
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let mut url = Url::parse("https://api.github.com/search/repositories")
            .expect("fixed GitHub search endpoint");
        url.query_pairs_mut()
            .append_pair("q", &format!("{query} in:name archived:false"))
            .append_pair("per_page", "8");
        tokio::time::timeout(METADATA_TIMEOUT, async {
            #[derive(Deserialize)]
            struct Item {
                full_name: String,
            }
            #[derive(Deserialize)]
            struct Search {
                items: Vec<Item>,
            }
            let response = self.get(url, &[API_HOST], ACCEPT_API).await?;
            let search: Search = serde_json::from_slice(&read_body(response, 512 * 1024).await?)
                .map_err(|_| DiscoveryError::InvalidResponse)?;
            Ok(search
                .items
                .into_iter()
                .filter_map(|item| {
                    let url = format!("https://github.com/{}", item.full_name);
                    releases_endpoint(&url).ok().map(|_| url)
                })
                .take(8)
                .collect())
        })
        .await
        .map_err(|_| DiscoveryError::Timeout)?
    }

    /// List recent public releases with downloadable Linux packages for an
    /// HTTPS GitHub repository URL.
    pub async fn github_releases(&self, repository: &str) -> Result<Vec<GitHubRelease>> {
        let url = releases_endpoint(repository)?;
        tokio::time::timeout(METADATA_TIMEOUT, async {
            let response = self.get(url, &[API_HOST], ACCEPT_API).await?;
            parse_releases(&read_body(response, RELEASE_BODY_LIMIT).await?)
        })
        .await
        .map_err(|_| DiscoveryError::Timeout)?
    }

    /// Download a release asset without running or installing it. Keep the
    /// returned private file alive for as long as callers use its path. The
    /// size and any GitHub-provided SHA-256 check transfer integrity, not
    /// publisher identity. Inspection and confirmation are still required.
    pub async fn download_github_asset(&self, asset: &GitHubAsset) -> Result<NamedTempFile> {
        let url = release_asset_url(&asset.download_url)?;
        let suffix = package_suffix(&asset.name).ok_or(DiscoveryError::InvalidInput(
            "Unsupported or invalid release asset filename",
        ))?;
        if asset.size == 0 {
            return Err(DiscoveryError::InvalidInput("Release asset is empty"));
        }
        if asset.size > DOWNLOAD_LIMIT {
            return Err(DiscoveryError::BodyTooLarge {
                limit: DOWNLOAD_LIMIT,
            });
        }
        tokio::time::timeout(DOWNLOAD_TIMEOUT, async {
            let mut response = self
                .get(url, DOWNLOAD_HOSTS, "application/octet-stream")
                .await?;
            check_length(&response, DOWNLOAD_LIMIT)?;
            if response
                .content_length()
                .is_some_and(|length| length != asset.size)
            {
                return Err(DiscoveryError::SizeMismatch);
            }

            let file = temporary_download("dropinstall-", suffix)?;
            write_download(file, asset, async || {
                response.chunk().await.map_err(network_error)
            })
            .await
        })
        .await
        .map_err(|_| DiscoveryError::Timeout)?
    }
}

fn releases_endpoint(repository: &str) -> Result<Url> {
    let invalid = || DiscoveryError::InvalidInput("Expected https://github.com/OWNER/REPOSITORY");
    let url = parse_input_url(repository.trim()).ok_or_else(invalid)?;
    validate_url(&url, &[HOST])?;
    let components: Vec<_> = url.path_segments().ok_or_else(invalid)?.collect();
    let (owner, repo) = match components.as_slice() {
        [owner, repo] | [owner, repo, "" | "releases"] | [owner, repo, "releases", ""] => {
            (*owner, *repo)
        }
        _ => return Err(invalid()),
    };
    if url.query().is_some() || !github_name(owner, 39, b"-") || !github_name(repo, 100, b"-_.") {
        return Err(invalid());
    }
    let mut endpoint = Url::parse("https://api.github.com/").expect("fixed GitHub API URL");
    endpoint
        .path_segments_mut()
        .expect("hierarchical URL")
        .extend(["repos", owner, repo, "releases"]);
    endpoint
        .query_pairs_mut()
        .append_pair("per_page", &RELEASE_LIMIT.to_string());
    Ok(endpoint)
}

fn github_name(name: &str, limit: usize, punctuation: &[u8]) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && name.len() <= limit
        && name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || punctuation.contains(&ch))
}

fn parse_input_url(input: &str) -> Option<Url> {
    // Reject noncanonical slashes and embedded control characters that a
    // WHATWG URL parser would otherwise silently normalize.
    if input.len() > 2048
        || !input
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
        || input[8..].starts_with('/')
        || input.contains('\\')
        || input.chars().any(char::is_control)
    {
        return None;
    }
    Url::parse(input).ok()
}

fn release_asset_url(input: &str) -> Result<Url> {
    let invalid = || DiscoveryError::InvalidInput("Expected a GitHub release asset URL");
    let url = parse_input_url(input).ok_or_else(invalid)?;
    validate_url(&url, &[HOST])?;
    let segments: Vec<_> = url.path_segments().ok_or_else(invalid)?.collect();
    match segments.as_slice() {
        [owner, repo, "releases", "download", tag, file]
            if github_name(owner, 39, b"-")
                && github_name(repo, 100, b"-_.")
                && !tag.is_empty()
                && !file.is_empty()
                && url.query().is_none() =>
        {
            Ok(url)
        }
        _ => Err(invalid()),
    }
}

fn package_suffix(name: &str) -> Option<&'static str> {
    if !github_name(name, 255, b"._+-") || name.starts_with(['.', '-']) {
        return None;
    }
    let name = name.to_ascii_lowercase();
    [
        ".deb",
        ".rpm",
        ".AppImage",
        ".flatpak",
        ".flatpakref",
        ".pkg.tar.zst",
        ".pkg.tar.xz",
        ".pkg.tar.gz",
        ".pkg.tar.bz2",
        ".pkg.tar",
    ]
    .into_iter()
    .find(|suffix| name.ends_with(&suffix.to_ascii_lowercase()))
}

async fn write_download<T: AsRef<[u8]>>(
    file: NamedTempFile,
    asset: &GitHubAsset,
    mut next_chunk: impl AsyncFnMut() -> Result<Option<T>>,
) -> Result<NamedTempFile> {
    // `reopen` checks the file identity and gives the writer its own cursor.
    // Retain the guard here so an error or cancellation unlinks the path.
    let mut writer = tokio::fs::File::from_std(file.reopen()?);
    let mut total = 0;
    let mut sha256 = asset.sha256.map(|_| Sha256::new());
    while let Some(chunk) = next_chunk().await? {
        let chunk = chunk.as_ref();
        total = add_length(total, chunk.len(), DOWNLOAD_LIMIT)?;
        if total > asset.size {
            return Err(DiscoveryError::SizeMismatch);
        }
        if let Some(hasher) = &mut sha256 {
            hasher.update(chunk);
        }
        writer.write_all(chunk).await?;
    }
    if total != asset.size {
        return Err(DiscoveryError::SizeMismatch);
    }
    if let Some((hasher, expected)) = sha256.zip(asset.sha256) {
        let actual: [u8; 32] = hasher.finalize().into();
        if actual != expected {
            return Err(DiscoveryError::DigestMismatch);
        }
    }
    writer.flush().await?;
    Ok(file)
}

fn parse_sha256(value: &str) -> Option<[u8; 32]> {
    let hex = value.strip_prefix("sha256:")?.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let mut digest = [0; 32];
    for (byte, pair) in digest.iter_mut().zip(hex.as_chunks::<2>().0) {
        let high = (pair[0] as char).to_digit(16)? as u8;
        let low = (pair[1] as char).to_digit(16)? as u8;
        *byte = (high << 4) | low;
    }
    Some(digest)
}

#[derive(Deserialize)]
struct ReleaseRecord {
    tag_name: String,
    name: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<AssetRecord>,
}

#[derive(Deserialize)]
struct AssetRecord {
    name: String,
    size: u64,
    state: String,
    browser_download_url: String,
    digest: Option<String>,
}

fn parse_releases(body: &[u8]) -> Result<Vec<GitHubRelease>> {
    let raw: Vec<ReleaseRecord> =
        serde_json::from_slice(body).map_err(|_| DiscoveryError::InvalidResponse)?;
    Ok(raw
        .into_iter()
        .filter(|release| !release.draft)
        .take(RELEASE_LIMIT)
        .map(|release| GitHubRelease {
            tag: display_text(&release.tag_name, 128),
            name: optional_text(release.name, 128),
            prerelease: release.prerelease,
            assets: release
                .assets
                .into_iter()
                .filter_map(|asset| {
                    if asset.state != "uploaded" || asset.size == 0 || asset.size > DOWNLOAD_LIMIT {
                        return None;
                    }
                    package_suffix(&asset.name)?;
                    let url = release_asset_url(&asset.browser_download_url).ok()?;
                    let sha256 = match asset.digest {
                        Some(value) => Some(parse_sha256(&value)?),
                        None => None,
                    };
                    Some(GitHubAsset {
                        name: asset.name,
                        size: asset.size,
                        download_url: url.into(),
                        sha256,
                    })
                })
                .take(ASSETS_PER_RELEASE_LIMIT)
                .collect(),
        })
        .filter(|release| !release.assets.is_empty())
        .collect())
}

#[cfg(test)]
mod tests {
    use std::future::{Future, pending, poll_fn};
    use std::os::unix::fs::PermissionsExt;
    use std::task::Poll;

    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    }

    fn test_asset() -> GitHubAsset {
        GitHubAsset {
            name: "example.deb".into(),
            size: 3,
            download_url: "https://github.com/owner/repo/releases/download/v1/example.deb".into(),
            sha256: Some(Sha256::digest(b"abc").into()),
        }
    }

    #[test]
    fn builds_only_github_repository_api_urls() {
        for value in [
            "https://github.com/owner/repo",
            "https://github.com/owner/repo/",
            "https://github.com/owner/repo/releases/",
        ] {
            assert_eq!(
                releases_endpoint(value).unwrap().as_str(),
                "https://api.github.com/repos/owner/repo/releases?per_page=10"
            );
        }
        for value in [
            "https://notgithub.com/owner/repo",
            "https://github.com/owner/repo/issues",
            "https://github.com/owner/repo//",
            "https://github.com/owner/repo/releases//",
            "https://github.com/owner/repo?other=value",
            "https://github.com/%2fowner/repo",
            "https://github.com/owner/repo\\more",
            "https://git\nhub.com/owner/repo",
        ] {
            assert!(releases_endpoint(value).is_err(), "{value}");
        }
    }

    #[test]
    fn parses_releases_and_keeps_supported_assets_only() {
        let releases = parse_releases(include_bytes!("fixtures/github-releases.json")).unwrap();
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].tag, "v1.0");
        assert!(releases[0].prerelease);
        assert_eq!(releases[0].assets.len(), 1);
        assert_eq!(releases[0].assets[0].name, "example-x86_64.AppImage");
        assert_eq!(releases[0].assets[0].size, 512);
    }

    #[test]
    fn digest_metadata_is_optional_but_invalid_values_are_not_ignored() {
        let mut body: serde_json::Value =
            serde_json::from_slice(include_bytes!("fixtures/github-releases.json")).unwrap();
        let valid = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        for (digest, expected) in [
            (serde_json::Value::Null, None),
            (valid.into(), test_asset().sha256),
        ] {
            body[0]["assets"][0]["digest"] = digest;
            let releases = parse_releases(&serde_json::to_vec(&body).unwrap()).unwrap();
            assert_eq!(releases[0].assets[0].sha256, expected);
        }
        for invalid in [
            "",
            "sha256:abcd",
            &valid.replace("sha256:", "sha512:"),
            &valid.replace('a', "z"),
        ] {
            body[0]["assets"][0]["digest"] = invalid.into();
            assert!(
                parse_releases(&serde_json::to_vec(&body).unwrap())
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn checks_size_and_digest_across_chunks_and_removes_rejected_files() {
        runtime().block_on(async {
            let asset = test_asset();
            for (tail, expected_error) in [
                (b"c".as_slice(), None),
                (b"d".as_slice(), Some("digest")),
                (b"".as_slice(), Some("size")),
                (b"cd".as_slice(), Some("size")),
            ] {
                let file = temporary_download("dropinstall-", ".deb").unwrap();
                let path = file.path().to_owned();
                let mut chunks = [b"ab".as_slice(), tail].into_iter();
                let result = write_download(file, &asset, async || Ok(chunks.next())).await;
                match (result, expected_error) {
                    (Ok(file), None) => assert_eq!(std::fs::read(file.path()).unwrap(), b"abc"),
                    (Err(DiscoveryError::DigestMismatch), Some("digest"))
                    | (Err(DiscoveryError::SizeMismatch), Some("size")) => (),
                    (result, expected) => {
                        panic!("unexpected result {result:?}; expected {expected:?}")
                    }
                }
                assert!(!path.exists());
            }
        });
    }

    #[test]
    fn cancelling_a_partial_download_removes_the_file() {
        runtime().block_on(async {
            use std::cell::Cell;

            let file = temporary_download("dropinstall-", ".deb").unwrap();
            let path = file.path().to_owned();
            let asset = test_asset();
            let calls = Cell::new(0);
            let mut download = Box::pin(write_download(file, &asset, async || {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Ok(Some(b"a".as_slice()))
                } else {
                    pending::<Result<Option<&[u8]>>>().await
                }
            }));
            // Wait until streaming reaches the stalled second chunk.
            poll_fn(|cx| {
                assert!(download.as_mut().poll(cx).is_pending());
                if calls.get() == 2 {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
            assert!(path.exists());
            drop(download);
            assert!(!path.exists());
        });
    }

    #[test]
    fn filename_is_never_used_as_a_path() {
        for value in [
            "../escape.deb",
            "some/path.deb",
            "some\\path.deb",
            "-flag.rpm",
            "evil\0.deb",
            "evil.deb.png",
        ] {
            assert_eq!(package_suffix(value), None, "{value}");
        }
        assert_eq!(package_suffix("foo.pkg.tar.zst"), Some(".pkg.tar.zst"));
        let file =
            temporary_download("dropinstall-", package_suffix("test.AppImage").unwrap()).unwrap();
        let path = file.path().to_owned();
        assert!(path.to_string_lossy().ends_with(".AppImage"));
        assert_eq!(
            file.as_file().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(file);
        assert!(!path.exists());
    }
}
