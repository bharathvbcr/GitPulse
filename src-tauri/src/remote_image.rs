//! Bounded HTTPS image fetcher for opt-in GitHub avatars and clicked Markdown
//! images.
//!
//! The desktop webview CSP enforces `img-src 'self' data: blob:` (no `https:`),
//! so the webview can never make direct outbound image requests. When the user
//! explicitly opts into GitHub avatars or clicks a withheld Markdown image, the
//! frontend requests the bytes through this module, which enforces offline mode,
//! HTTPS-only transport, host allowlisting for avatars, bounded timeouts,
//! bounded redirects, content-type validation, and strict response size caps,
//! returning base64 bytes that the frontend wraps in a local `blob:` URL.

use crate::ipc_error::CommandError;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use url::Url;

const AVATAR_HOST: &str = "avatars.githubusercontent.com";
const MAX_AVATAR_BYTES: usize = 512 * 1024; // 512 KiB
const MAX_MARKDOWN_IMAGE_BYTES: usize = 5 * 1024 * 1024; // 5 MiB
const IMAGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IMAGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteImageKind {
    Avatar,
    Markdown,
}

impl RemoteImageKind {
    pub fn parse(raw: &str) -> Result<Self, CommandError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "avatar" => Ok(Self::Avatar),
            "markdown" => Ok(Self::Markdown),
            _ => Err(CommandError::from(
                "Unsupported remote image kind; expected 'avatar' or 'markdown'.",
            )),
        }
    }

    fn max_bytes(self) -> usize {
        match self {
            Self::Avatar => MAX_AVATAR_BYTES,
            Self::Markdown => MAX_MARKDOWN_IMAGE_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteImagePayload {
    pub content_type: String,
    pub data_base64: String,
}

/// Validates that `raw_url` is a clean `https://` URL without credentials,
/// and for avatars enforces the `avatars.githubusercontent.com` host.
pub fn validate_remote_image_url(
    raw_url: &str,
    kind: RemoteImageKind,
) -> Result<Url, CommandError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err(CommandError::from("Image URL is empty or too long."));
    }
    let url =
        Url::parse(trimmed).map_err(|_| CommandError::from("Image URL is not a valid URL."))?;
    if url.scheme() != "https" {
        return Err(CommandError::from("Only https:// image URLs are allowed."));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(CommandError::from(
            "Image URL must not include credentials.",
        ));
    }
    let Some(host) = url.host_str() else {
        return Err(CommandError::from("Image URL has no host."));
    };
    if kind == RemoteImageKind::Avatar && !host.eq_ignore_ascii_case(AVATAR_HOST) {
        return Err(CommandError::from(
            "Avatar images may only be fetched from avatars.githubusercontent.com.",
        ));
    }
    Ok(url)
}

fn normalize_image_content_type(raw: Option<&str>) -> Result<String, CommandError> {
    let media_type = raw
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media_type.starts_with("image/") && media_type.len() <= 64 {
        Ok(media_type)
    } else {
        Err(CommandError::from(
            "Remote server did not return an image content type.",
        ))
    }
}

fn image_http_client() -> Result<reqwest::Client, CommandError> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| CommandError::from(format!("Cannot set up TLS for image fetch: {e}")))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
        .timeout(IMAGE_REQUEST_TIMEOUT)
        .connect_timeout(IMAGE_CONNECT_TIMEOUT)
        .user_agent(concat!("Waylode/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| CommandError::from("Failed to build remote image HTTP client."))
}

/// Fetches a remote HTTPS image with offline gating, bounded size, and
/// image MIME validation, returning base64-encoded bytes for a local `blob:` URL.
pub fn fetch_remote_image(
    raw_url: &str,
    kind: RemoteImageKind,
) -> Result<RemoteImagePayload, CommandError> {
    crate::offline::ensure_online("fetch remote image")?;
    let url = validate_remote_image_url(raw_url, kind)?;
    let max_bytes = kind.max_bytes();

    let run = async move {
        let client = image_http_client()?;
        let mut response = client
            .get(url)
            .header(reqwest::header::ACCEPT, "image/*")
            .send()
            .await
            .map_err(|e| CommandError::from(format!("Remote image request failed: {e}")))?;

        if !response.status().is_success() {
            return Err(CommandError::from(format!(
                "Remote image returned HTTP {}.",
                response.status().as_u16()
            )));
        }

        let content_type = normalize_image_content_type(
            response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
        )?;

        if let Some(declared) = response.content_length() {
            if declared > max_bytes as u64 {
                return Err(CommandError::from(format!(
                    "Remote image exceeds the {max_bytes}-byte size limit."
                )));
            }
        }

        let mut buf = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| CommandError::from("Failed reading remote image body."))?
        {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(CommandError::from(format!(
                    "Remote image exceeds the {max_bytes}-byte size limit."
                )));
            }
            buf.extend_from_slice(&chunk);
        }

        if buf.is_empty() {
            return Err(CommandError::from("Remote image response was empty."));
        }

        Ok(RemoteImagePayload {
            content_type,
            data_base64: base64::engine::general_purpose::STANDARD.encode(&buf),
        })
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(run))
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| CommandError::from(format!("Cannot create async runtime: {e}")))?;
        rt.block_on(run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env::{bind_env, env_serial};

    #[test]
    fn validates_avatar_and_markdown_urls() {
        assert!(validate_remote_image_url(
            "https://avatars.githubusercontent.com/u/1?s=64",
            RemoteImageKind::Avatar
        )
        .is_ok());
        assert!(validate_remote_image_url(
            "https://evil.example/avatar.png",
            RemoteImageKind::Avatar
        )
        .is_err());
        assert!(validate_remote_image_url(
            "http://avatars.githubusercontent.com/u/1",
            RemoteImageKind::Avatar
        )
        .is_err());
        assert!(validate_remote_image_url(
            "https://user:pass@avatars.githubusercontent.com/u/1",
            RemoteImageKind::Avatar
        )
        .is_err());
        assert!(validate_remote_image_url(
            "https://cdn.example/badge.svg",
            RemoteImageKind::Markdown
        )
        .is_ok());
        assert!(validate_remote_image_url(
            "http://cdn.example/badge.svg",
            RemoteImageKind::Markdown
        )
        .is_err());
    }

    #[test]
    fn validates_image_content_types() {
        assert_eq!(
            normalize_image_content_type(Some("image/png; charset=utf-8")).unwrap(),
            "image/png"
        );
        assert_eq!(
            normalize_image_content_type(Some("IMAGE/SVG+XML")).unwrap(),
            "image/svg+xml"
        );
        assert!(normalize_image_content_type(Some("text/html")).is_err());
        assert!(normalize_image_content_type(None).is_err());
    }

    #[test]
    fn fetch_remote_image_fails_fast_when_offline() {
        let serial = env_serial();
        let _env = bind_env(&serial).set(crate::offline::OFFLINE_ENV_VAR, "1");
        let err = fetch_remote_image(
            "https://avatars.githubusercontent.com/u/1?s=64",
            RemoteImageKind::Avatar,
        )
        .unwrap_err();
        assert!(err.message().contains("offline mode"));
    }
}
