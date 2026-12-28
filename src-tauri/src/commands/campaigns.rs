// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The two campaign commands only a person in the app may give: start and land.
//! MCP, the daemon and the command line have no way to either.

use super::policy::app_route;
use super::*;
use crate::campaigns::commands::{current_view, CampaignDagView};
use crate::campaigns::runner::{
    shared_campaign_runner, AgreedCampaign, CampaignConsent, CampaignLaunch, MaviCampaignLauncher,
};
use crate::ipc_error::CommandError;
use std::sync::Arc;

/// Starts a campaign after a person's consent to exactly what `agreed` shows.
#[tauri::command(async)]
pub async fn cmd_campaign_start(
    app: tauri::AppHandle,
    mavi: tauri::State<'_, crate::mavi::MaviState>,
    repo_path: String,
    campaign_id: String,
    agreed: AgreedCampaign,
    acknowledged: Option<bool>,
) -> Result<CampaignDagView, IpcError> {
    shared_campaign_runner().ensure_tauri_emitter(&app);
    let mavi = mavi.inner().clone();
    off_thread(move || {
        let consent = CampaignConsent::from_acknowledgement(acknowledged)?;
        if mavi.available_slots() == 0 {
            return Err(CommandError::plain(format!(
                "All {} Manvi agent slots are in use. Stop one, then start the campaign.",
                crate::mavi::MAX_LIVE
            )));
        }
        let launcher = Arc::new(MaviCampaignLauncher::new(app, mavi));
        let sup = shared_campaign_runner().start_campaign(
            &repo_path,
            &campaign_id,
            &agreed,
            CampaignLaunch {
                launcher,
                consent,
                route: app_route(),
            },
        )?;
        Ok(current_view(&sup))
    })
    .await
}

/// Lands a verified campaign on the checked-out branch.
#[tauri::command(async)]
pub async fn cmd_campaign_land(
    app: tauri::AppHandle,
    repo_path: String,
    campaign_id: String,
) -> Result<CampaignDagView, IpcError> {
    shared_campaign_runner().ensure_tauri_emitter(&app);
    off_thread(move || {
        let sup = shared_campaign_runner().land_campaign(&repo_path, &campaign_id, app_route())?;
        Ok(current_view(&sup))
    })
    .await
}
