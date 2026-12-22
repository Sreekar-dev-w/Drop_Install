//! On-demand package discovery. Provider metadata and downloaded files are
//! untrusted; this module never installs packages or executes scripts.

mod aur;
mod flathub;
mod github;
mod http;

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;

use tempfile::NamedTempFile;
use thiserror::Error;

fn temporary_download(prefix: &str, suffix: &str) -> std::io::Result<NamedTempFile> {
    tempfile::Builder::new()
        .prefix(prefix)
        .suffix(suffix)
        .permissions(Permissions::from_mode(0o600))
        .tempfile()
}

#[derive(Debug, Clone)]
pub struct FlathubApp {
    pub app_id: String,
    pub name: String,
    pub summary: Option<String>,
    pub page_url: String,
}

#[derive(Debug, Clone)]
pub struct AurPackage {
    pub name: String,
    pub package_base: String,
    pub version: String,
    pub description: Option<String>,
    pub maintainer: Option<String>,
    pub votes: u64,
    pub out_of_date: bool,
    pub page_url: String,
}

#[derive(Debug, Clone)]
pub struct GitHubRelease {
    pub tag: String,
    pub name: Option<String>,
    pub prerelease: bool,
    pub assets: Vec<GitHubAsset>,
}

#[derive(Debug, Clone)]
pub struct GitHubAsset {
    pub name: String,
    pub size: u64,
    pub download_url: String,
    sha256: Option<[u8; 32]>,
}

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("{0}")]
    InvalidInput(&'static str),
    #[error("Discovery request timed out")]
    Timeout,
    #[error("Discovery network request failed")]
    Network(#[source] reqwest::Error),
    #[error("Provider returned HTTP {0}")]
    Status(reqwest::StatusCode),
    #[error("Provider response exceeds the {limit}-byte limit")]
    BodyTooLarge { limit: u64 },
    #[error("Provider returned an invalid response")]
    InvalidResponse,
    #[error("Download size does not match the release asset metadata")]
    SizeMismatch,
    #[error("Download SHA-256 does not match the release asset metadata")]
    DigestMismatch,
    #[error("Could not write the temporary download: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, DiscoveryError>;

/// Shared HTTP client. Requests run only when explicitly invoked.
#[derive(Debug, Clone)]
pub struct DiscoveryClient {
    http: reqwest::Client,
}
