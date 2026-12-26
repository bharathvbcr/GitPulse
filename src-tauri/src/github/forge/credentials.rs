// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Saving, removing and reporting the forge and tracker tokens kept in the OS
//! credential store, for Settings. A token goes in and is never handed back.

use super::bitbucket::{BITBUCKET_KEYCHAIN_SERVICE, BITBUCKET_TOKEN_ENVS};
use super::gitlab::{GitLabProvider, GITLAB_KEYCHAIN_SERVICE};
use super::trackers::{
    jira_account, JIRA_KEYCHAIN_SERVICE, JIRA_TOKEN_ENVS, LINEAR_ACCOUNT, LINEAR_KEYCHAIN_SERVICE,
    LINEAR_TOKEN_ENVS,
};
use super::{
    env_token, is_valid_forge_authority, keychain, validate_forge_token, validate_https_api_base,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};

/// A service whose token Waylode keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationProvider {
    Gitlab,
    Bitbucket,
    Linear,
    Jira,
}

/// Where a request to the service would take its token from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationTokenSource {
    /// The OS credential store.
    Store,
    /// An environment variable.
    Env,
    None,
}

/// What Settings shows for one service. Never holds the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationTokenStatus {
    pub source: IntegrationTokenSource,
    /// Why a token can't be read, saved or removed here.
    pub store_error: Option<String>,
}

/// The names one service's token is kept and looked up under.
struct TokenItem {
    service: &'static str,
    account: String,
    envs: &'static [&'static str],
}

/// `site` is the GitLab host or the Jira site address; the other services have
/// one address each.
fn token_item(
    provider: IntegrationProvider,
    site: Option<&str>,
) -> Result<TokenItem, CommandError> {
    let site = site.map(str::trim).unwrap_or_default();
    Ok(match provider {
        IntegrationProvider::Gitlab => {
            let host = site.to_ascii_lowercase();
            if !is_valid_forge_authority(&host) {
                return Err(CommandError::from(
                    "Enter the GitLab host on its own, for example gitlab.com.",
                ));
            }
            TokenItem {
                service: GITLAB_KEYCHAIN_SERVICE,
                envs: GitLabProvider::token_envs(&host),
                account: host,
            }
        }
        IntegrationProvider::Bitbucket => TokenItem {
            service: BITBUCKET_KEYCHAIN_SERVICE,
            account: "bitbucket.org".to_string(),
            envs: BITBUCKET_TOKEN_ENVS,
        },
        IntegrationProvider::Linear => TokenItem {
            service: LINEAR_KEYCHAIN_SERVICE,
            account: LINEAR_ACCOUNT.to_string(),
            envs: LINEAR_TOKEN_ENVS,
        },
        IntegrationProvider::Jira => TokenItem {
            service: JIRA_KEYCHAIN_SERVICE,
            account: jira_account(&validate_https_api_base(site)?),
            envs: JIRA_TOKEN_ENVS,
        },
    })
}

fn status_of(item: &TokenItem) -> IntegrationTokenStatus {
    let (saved, read_error) = match keychain::is_saved(item.service, &item.account) {
        Ok(saved) => (saved, None),
        Err(why) => (false, Some(why)),
    };
    let source = if saved {
        IntegrationTokenSource::Store
    } else if env_token(item.envs).is_some() {
        IntegrationTokenSource::Env
    } else {
        IntegrationTokenSource::None
    };
    IntegrationTokenStatus {
        source,
        store_error: read_error.or_else(keychain::write_refusal),
    }
}

/// Where `provider`'s token would come from now.
pub fn token_status(
    provider: IntegrationProvider,
    site: Option<&str>,
) -> Result<IntegrationTokenStatus, CommandError> {
    Ok(status_of(&token_item(provider, site)?))
}

/// Saves `token`, replacing the one saved before.
pub fn save_token(
    provider: IntegrationProvider,
    site: Option<&str>,
    token: &str,
) -> Result<IntegrationTokenStatus, CommandError> {
    let item = token_item(provider, site)?;
    let token = validate_forge_token(token)?;
    keychain::save(item.service, &item.account, token)?;
    Ok(status_of(&item))
}

/// Removes the saved token. One in the environment stays, and the status says so.
pub fn delete_token(
    provider: IntegrationProvider,
    site: Option<&str>,
) -> Result<IntegrationTokenStatus, CommandError> {
    let item = token_item(provider, site)?;
    keychain::delete(item.service, &item.account)?;
    Ok(status_of(&item))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_kept_under_the_names_a_lookup_asks_for() {
        let named = |provider, site| {
            let item = token_item(provider, site).unwrap();
            (item.service, item.account)
        };
        assert_eq!(
            named(
                IntegrationProvider::Gitlab,
                Some(" GitLab.example.com:8443 ")
            ),
            (
                "com.gitpulse.desktop.forge.gitlab",
                "gitlab.example.com:8443".to_string()
            )
        );
        assert_eq!(
            named(IntegrationProvider::Bitbucket, None),
            (
                "com.gitpulse.desktop.forge.bitbucket",
                "bitbucket.org".to_string()
            )
        );
        assert_eq!(
            named(IntegrationProvider::Linear, None),
            ("com.gitpulse.desktop.tracker.linear", "linear".to_string())
        );
        assert_eq!(
            named(
                IntegrationProvider::Jira,
                Some("https://Acme.atlassian.net/jira")
            ),
            (
                "com.gitpulse.desktop.tracker.jira",
                "acme.atlassian.net".to_string()
            )
        );
    }

    #[test]
    fn an_address_no_request_could_use_is_refused() {
        for site in [None, Some(""), Some("https://gitlab.com"), Some("a/b")] {
            assert!(token_item(IntegrationProvider::Gitlab, site).is_err());
        }
        for site in [
            None,
            Some("acme.atlassian.net"),
            Some("http://acme.atlassian.net"),
        ] {
            assert!(token_item(IntegrationProvider::Jira, site).is_err());
        }
    }

    #[test]
    fn an_environment_token_is_reported_only_for_a_host_it_would_be_sent_to() {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("WAYLODE_GITLAB_HOSTS")
            .remove("GL_TOKEN")
            .set("GITLAB_TOKEN", concat!("canary", "-inert-0000"));
        let source = |site| {
            token_status(IntegrationProvider::Gitlab, Some(site))
                .unwrap()
                .source
        };
        assert_eq!(source("gitlab.com"), IntegrationTokenSource::Env);
        assert_eq!(
            source("gitlab.example.invalid"),
            IntegrationTokenSource::None
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_provisioned_token_is_reported_and_never_written_over() {
        let serial = crate::test_support::env::env_serial();
        crate::headless_credentials::reset_fd_secrets_for_test();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove(crate::headless_credentials::FORGE_CREDENTIALS_FILE_ENV)
            .remove(crate::headless_credentials::CREDENTIALS_FILE_ENV);
        crate::headless_credentials::seed_fd_secrets_for_test(&[(
            "com.gitpulse.desktop.tracker.linear:linear",
            concat!("provisioned", "-inert-0000"),
        )]);
        let status = token_status(IntegrationProvider::Linear, None).unwrap();
        assert_eq!(status.source, IntegrationTokenSource::Store);
        let replacement = concat!("another", "-inert-0000");
        assert!(save_token(IntegrationProvider::Linear, None, replacement).is_err());
        assert!(delete_token(IntegrationProvider::Linear, None).is_err());
        crate::headless_credentials::reset_fd_secrets_for_test();
    }

    #[test]
    fn an_empty_or_multi_line_token_is_refused_before_the_store_is_asked() {
        for token in ["", "  ", "one\ntwo"] {
            assert!(save_token(IntegrationProvider::Linear, None, token).is_err());
        }
    }
}
