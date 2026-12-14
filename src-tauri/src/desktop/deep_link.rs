//! Trust-gated `waylode://`, legacy `gitpulse://`, and `https://waylode.vbcr.dev/open/*`
//! deep-link router for Waylode Primary (offline edition).
//!
//! Parsing and closed-grammar validation live in the shared
//! [`waylode_protocol::deep_link`] crate so Waylode Primary, Waylode Labs, and
//! the web portal never drift. Primary enforces its strict offline boundary:
//! `labs-grant` links are rejected locally without invoking any cloud endpoint
//! or logging the grant token.

use std::path::Path;

pub use waylode_protocol::deep_link::{
    is_supported_deep_link_uri, parse_deep_link, DeepLinkError, DeepLinkRouteSummary,
    DeepLinkTarget, ParsedDeepLink, CANONICAL_SCHEME, LEGACY_SCHEME, MAX_DEEP_LINK_BYTES,
    UNIVERSAL_LINK_HOST, UNIVERSAL_LINK_PATH_PREFIX, UNIVERSAL_LINK_SCHEME,
};

const PRIMARY_OFFLINE_LABS_GRANT_REASON: &str =
    "Waylode Primary is offline-only and does not apply Labs cloud grant tokens. Open this link in Waylode Labs instead.";

fn enforce_primary_boundary(target: &DeepLinkTarget) -> Result<(), DeepLinkError> {
    if matches!(target, DeepLinkTarget::LabsGrant { .. }) {
        return Err(DeepLinkError::OfflineEditionBoundary {
            route: "labs-grant",
            reason: PRIMARY_OFFLINE_LABS_GRANT_REASON.to_string(),
        });
    }
    Ok(())
}

/// Parses and trust-checks a deep link using an injected trust verifier.
///
/// Repo deep links fail closed with [`DeepLinkError::UntrustedRepository`] if
/// `check_trust` refuses the path. `labs-grant` links fail closed with
/// [`DeepLinkError::OfflineEditionBoundary`] to preserve Primary's offline
/// boundary.
pub fn route_deep_link_with_trust<F>(
    raw: &str,
    check_trust: F,
) -> Result<DeepLinkRouteSummary, DeepLinkError>
where
    F: Fn(&Path) -> Result<(), String>,
{
    let parsed = parse_deep_link(raw)?;
    enforce_primary_boundary(&parsed.target)?;
    match &parsed.target {
        DeepLinkTarget::Repo { path, .. } => match check_trust(path) {
            Ok(()) => Ok(parsed.to_summary(true, false, None)),
            Err(reason) => Err(DeepLinkError::UntrustedRepository {
                path: path.clone(),
                reason,
            }),
        },
        _ => Ok(parsed.to_summary(true, false, None)),
    }
}

/// Parses and evaluates trust status without throwing on an untrusted repo, so
/// the UI can present the explicit confirmation/trust prompt before acting.
///
/// `labs-grant` links still fail closed with [`DeepLinkError::OfflineEditionBoundary`].
pub fn inspect_deep_link_with_trust<F>(
    raw: &str,
    check_trust: F,
) -> Result<DeepLinkRouteSummary, DeepLinkError>
where
    F: Fn(&Path) -> Result<(), String>,
{
    let parsed = parse_deep_link(raw)?;
    enforce_primary_boundary(&parsed.target)?;
    match &parsed.target {
        DeepLinkTarget::Repo { path, .. } => match check_trust(path) {
            Ok(()) => Ok(parsed.to_summary(true, false, None)),
            Err(reason) => Ok(parsed.to_summary(false, true, Some(reason))),
        },
        _ => Ok(parsed.to_summary(true, false, None)),
    }
}

/// Production deep-link router enforcing [`crate::repository_trust::require`]
/// and Primary's offline boundary.
pub fn route_deep_link(raw: &str) -> Result<DeepLinkRouteSummary, DeepLinkError> {
    route_deep_link_with_trust(raw, |path| {
        crate::repository_trust::require(path).map_err(|e| e.message().to_string())
    })
}

/// Production deep-link inspector that surfaces `trust_required: true` for
/// untrusted repositories and confirmation-gated routes while enforcing
/// Primary's offline boundary for `labs-grant` links.
pub fn inspect_deep_link(raw: &str) -> Result<DeepLinkRouteSummary, DeepLinkError> {
    inspect_deep_link_with_trust(raw, |path| {
        crate::repository_trust::require(path).map_err(|e| e.message().to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const SAMPLE_JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1aWQtMTIifQ.sig1234567890";

    #[test]
    fn parses_canonical_legacy_and_universal_links_identically_to_labs() {
        let repo = parse_deep_link(
            "waylode://repo?path=%2FUsers%2Fdev%2Fproject&file=src%2Fmain.rs&line=42&col=7",
        )
        .expect("repo link");
        assert!(!repo.legacy_scheme);
        assert_eq!(
            repo.target,
            DeepLinkTarget::Repo {
                path: PathBuf::from("/Users/dev/project"),
                file: Some("src/main.rs".to_string()),
                line: Some(42),
                column: Some(7),
            }
        );

        let referral = inspect_deep_link_with_trust(
            "https://waylode.vbcr.dev/open/referral?code=WLD-7K9P-2M4X",
            |_| Ok(()),
        )
        .expect("referral universal link");
        assert_eq!(referral.kind, "referral");
        assert_eq!(referral.scheme, "https");
        assert_eq!(referral.referral_code.as_deref(), Some("WLD-7K9P-2M4X"));
        assert!(!referral.trusted);
        assert!(referral.trust_required);

        let referral_custom =
            inspect_deep_link_with_trust("waylode://referral?code=WLD-7K9P-2M4X", |_| Ok(()))
                .expect("referral custom scheme");
        assert_eq!(referral_custom.kind, "referral");
        assert_eq!(
            referral_custom.referral_code.as_deref(),
            Some("WLD-7K9P-2M4X")
        );
    }

    #[test]
    fn primary_enforces_offline_boundary_for_labs_grant_without_leaking_token() {
        for uri in [
            format!("https://waylode.vbcr.dev/open/labs-grant#token={SAMPLE_JWT}"),
            format!("waylode://labs-grant?token={SAMPLE_JWT}"),
        ] {
            let err = inspect_deep_link_with_trust(&uri, |_| Ok(()))
                .expect_err("Primary must reject labs-grant links offline");
            assert!(matches!(
                err,
                DeepLinkError::OfflineEditionBoundary {
                    route: "labs-grant",
                    ..
                }
            ));
            assert!(!err.to_string().contains(SAMPLE_JWT));
            assert!(!format!("{err:?}").contains(SAMPLE_JWT));
        }
    }

    #[test]
    fn enforces_explicit_trust_gate_before_opening_repo() {
        let err = route_deep_link_with_trust("waylode://repo?path=/Users/dev/untrusted", |_| {
            Err("REPOSITORY_TRUST_REQUIRED".to_string())
        })
        .expect_err("untrusted repo must fail closed");
        assert!(matches!(err, DeepLinkError::UntrustedRepository { .. }));

        let inspected =
            inspect_deep_link_with_trust("waylode://repo?path=/Users/dev/untrusted", |_| {
                Err("REPOSITORY_TRUST_REQUIRED".to_string())
            })
            .expect("inspect returns summary");
        assert!(!inspected.trusted);
        assert!(inspected.trust_required);
        assert_eq!(inspected.kind, "repo");
    }
}
