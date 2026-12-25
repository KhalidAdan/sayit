//! Self-update, the half every OS shares: ask the latest release whether
//! there is a newer sayit, download it, and refuse anything the release key
//! didn't sign. Installing it is the platform's business.

use base64::prelude::{Engine as _, BASE64_STANDARD};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use std::collections::HashMap;

/// Written by the release workflow, in the format every sayit since the
/// first updater reads: an older install finds this build in it, and this
/// build finds the next one.
const MANIFEST_URL: &str =
    "https://github.com/KhalidAdan/sayit/releases/latest/download/latest.json";
const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDI1QjFFMkUzQzJCQ0E2MApSV1JneWlzOExoNWJBbndKMzBOMXdCbmZIS3BaMDhsK0ozOFdOeklsZlBnb1NDSEVlbXo0elhUSgo=";

#[derive(serde::Deserialize)]
struct Manifest {
    version: String,
    /// Keyed by target, e.g. "windows-x86_64-nsis".
    platforms: HashMap<String, Download>,
}

#[derive(serde::Deserialize)]
struct Download {
    url: String,
    signature: String,
}

/// A newer sayit, downloaded and verified, ready to install.
pub struct Update {
    pub version: String,
    pub bytes: Vec<u8>,
}

/// Fetch what's newer than this build, if anything is. `targets` names the
/// manifest entries this install can use, best first.
pub async fn fetch(targets: &[&str]) -> Option<Update> {
    let (version, download) = match check(targets).await {
        Ok(Some(found)) => found,
        Ok(None) => {
            println!("[update] up to date");
            return None;
        }
        Err(e) => {
            eprintln!("[update] check failed (offline is fine): {e}");
            return None;
        }
    };
    println!("[update] v{version} available — downloading");
    match get(&download).await {
        Ok(bytes) => Some(Update { version, bytes }),
        Err(e) => {
            eprintln!("[update] download failed: {e}");
            None
        }
    }
}

async fn check(targets: &[&str]) -> Result<Option<(String, Download)>, String> {
    let manifest = request(MANIFEST_URL)
        .await?
        .json::<Manifest>()
        .await
        .map_err(|e| e.to_string())?;
    pick(manifest, env!("CARGO_PKG_VERSION"), targets)
}

fn pick(
    mut manifest: Manifest,
    current: &str,
    targets: &[&str],
) -> Result<Option<(String, Download)>, String> {
    let version = manifest.version.trim_start_matches('v').to_string();
    let newest = Version::parse(&version).map_err(|e| e.to_string())?;
    let current = Version::parse(current).map_err(|e| e.to_string())?;
    if newest <= current {
        return Ok(None);
    }
    targets
        .iter()
        .find_map(|target| manifest.platforms.remove(*target))
        .map(|download| Some((version, download)))
        .ok_or_else(|| format!("the release has none of {targets:?}"))
}

async fn get(download: &Download) -> Result<Vec<u8>, String> {
    let bytes = request(&download.url)
        .await?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    verify(&bytes, &download.signature)?;
    Ok(bytes.into())
}

async fn request(url: &str) -> Result<reqwest::Response, String> {
    reqwest::Client::builder()
        .user_agent(concat!("sayit/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())
}

/// Is `data` signed by the release key? Both the key and the signature
/// travel as base64 around minisign's own text format.
pub fn verify(data: &[u8], signature: &str) -> Result<(), String> {
    let text = |encoded: &str| {
        let bytes = BASE64_STANDARD
            .decode(encoded.trim())
            .map_err(|e| e.to_string())?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
    };
    let key = PublicKey::decode(&text(PUBLIC_KEY)?).map_err(|e| e.to_string())?;
    let signature = Signature::decode(&text(signature)?).map_err(|e| e.to_string())?;
    key.verify(data, &signature, true)
        .map_err(|e| format!("signature check failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_release_is_signed_with_the_key_this_build_trusts() {
        assert!(include_str!("../tauri.conf.json").contains(PUBLIC_KEY));
    }

    /// The shape of the real v0.7.0 manifest.
    fn manifest(version: &str) -> Manifest {
        serde_json::from_str(&format!(
            r#"{{
                "version": "{version}",
                "notes": "",
                "pub_date": "2026-01-01T00:00:00Z",
                "platforms": {{
                    "windows-x86_64": {{ "url": "https://x/any.msi", "signature": "a" }},
                    "windows-x86_64-nsis": {{ "url": "https://x/setup.exe", "signature": "b" }}
                }}
            }}"#
        ))
        .unwrap()
    }

    fn picked(version: &str, targets: &[&str]) -> Option<String> {
        pick(manifest(version), "0.7.0", targets)
            .unwrap()
            .map(|(_, download)| download.url)
    }

    #[test]
    fn only_a_newer_version_is_an_update() {
        let targets = ["windows-x86_64"];
        assert_eq!(picked("0.7.0", &targets), None);
        assert_eq!(picked("0.6.9", &targets), None);
        assert!(picked("0.7.1", &targets).is_some());
        assert!(picked("v0.10.0", &targets).is_some());
    }

    #[test]
    fn the_best_target_wins_and_the_plain_one_is_the_fallback() {
        let url = picked("1.0.0", &["windows-x86_64-nsis", "windows-x86_64"]);
        assert_eq!(url.as_deref(), Some("https://x/setup.exe"));
        let url = picked("1.0.0", &["windows-x86_64-msi", "windows-x86_64"]);
        assert_eq!(url.as_deref(), Some("https://x/any.msi"));
    }

    #[test]
    fn a_release_without_our_target_is_an_error() {
        assert!(pick(manifest("1.0.0"), "0.7.0", &["linux-x86_64-bin"]).is_err());
    }

    #[test]
    fn the_key_parses_and_garbage_is_refused() {
        // A well-formed signature by someone else's key: right shape, wrong key.
        let stranger = "untrusted comment: signature from minisign secret key\n\
            RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=\n\
            trusted comment: timestamp:1555779966\tfile:test\n\
            QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==";
        let refused = verify(b"test", &BASE64_STANDARD.encode(stranger)).unwrap_err();
        assert!(refused.starts_with("signature check failed"), "{refused}");
        assert!(verify(b"test", "not base64!").is_err());
    }
}
