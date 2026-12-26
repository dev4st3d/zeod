//! Installed Windows update boundary.
//!
//! These functions are blocking and must only be called from a background executor.

#[cfg(windows)]
use velopack::{Error, UpdateCheck, UpdateManager, VelopackAsset, sources::HttpSource};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(windows)]
const UPDATE_BASE_URL: &str = "https://github.com/dev4st3d/zeod/releases/latest/download";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    Current,
    Available { version: String },
    Prepared { version: String },
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareOutcome {
    Current,
    Prepared { version: String },
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleOutcome {
    Scheduled,
    Unavailable,
    NotPrepared,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateFailure(&'static str);

impl UpdateFailure {
    pub fn message(&self) -> &'static str {
        self.0
    }
}

pub fn check_for_update() -> Result<CheckOutcome, UpdateFailure> {
    #[cfg(windows)]
    return with_manager(Stage::Check, CheckOutcome::Unavailable, |manager| {
        if let Some(asset) = pending_update(&manager)? {
            return Ok(CheckOutcome::Prepared {
                version: asset.Version,
            });
        }
        match manager
            .check_for_updates()
            .map_err(|e| map_error(Stage::Check, e))?
        {
            UpdateCheck::UpdateAvailable(update) => {
                validate_asset(&update.TargetFullRelease)?;
                Ok(CheckOutcome::Available {
                    version: update.TargetFullRelease.Version,
                })
            }
            UpdateCheck::NoUpdateAvailable | UpdateCheck::RemoteIsEmpty => {
                Ok(CheckOutcome::Current)
            }
        }
    });
    #[cfg(not(windows))]
    Ok(CheckOutcome::Unavailable)
}

pub fn prepare_update() -> Result<PrepareOutcome, UpdateFailure> {
    #[cfg(windows)]
    return with_manager(Stage::Check, PrepareOutcome::Unavailable, |manager| {
        if let Some(asset) = pending_update(&manager)? {
            return Ok(PrepareOutcome::Prepared {
                version: asset.Version,
            });
        }
        let UpdateCheck::UpdateAvailable(update) = manager
            .check_for_updates()
            .map_err(|e| map_error(Stage::Check, e))?
        else {
            return Ok(PrepareOutcome::Current);
        };
        validate_asset(&update.TargetFullRelease)?;
        manager
            .download_updates(&update, None)
            .map_err(|e| map_error(Stage::Prepare, e))?;
        let Some(asset) = pending_update(&manager)? else {
            return Err(UpdateFailure(
                "The update could not be verified or prepared. Nothing was installed.",
            ));
        };
        if asset.Version != update.TargetFullRelease.Version {
            return Err(UpdateFailure(
                "The prepared update did not match the release that was checked. Try again.",
            ));
        }
        Ok(PrepareOutcome::Prepared {
            version: asset.Version,
        })
    });
    #[cfg(not(windows))]
    Ok(PrepareOutcome::Unavailable)
}

pub fn schedule_prepared_update(version: &str) -> Result<ScheduleOutcome, UpdateFailure> {
    #[cfg(windows)]
    return with_manager(Stage::Schedule, ScheduleOutcome::Unavailable, |manager| {
        let Some(asset) = pending_update(&manager)? else {
            return Ok(ScheduleOutcome::NotPrepared);
        };
        if asset.Version != version {
            return Ok(ScheduleOutcome::NotPrepared);
        }
        manager
            .wait_exit_then_apply_updates(&asset, false, true, Vec::<String>::new())
            .map_err(|e| map_error(Stage::Schedule, e))?;
        Ok(ScheduleOutcome::Scheduled)
    });
    #[cfg(not(windows))]
    {
        let _ = version;
        Ok(ScheduleOutcome::Unavailable)
    }
}

#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
enum Stage {
    Check,
    Prepare,
    Schedule,
}

#[cfg(windows)]
fn with_manager<T>(
    stage: Stage,
    unavailable: T,
    f: impl FnOnce(UpdateManager) -> Result<T, UpdateFailure>,
) -> Result<T, UpdateFailure> {
    match UpdateManager::new(HttpSource::new(UPDATE_BASE_URL), None, None) {
        Ok(manager) => f(manager),
        Err(Error::NotInstalled(_)) => Ok(unavailable),
        Err(error) => Err(map_error(stage, error)),
    }
}

#[cfg(windows)]
fn pending_update(manager: &UpdateManager) -> Result<Option<VelopackAsset>, UpdateFailure> {
    let Some(asset) = manager.get_update_pending_restart() else {
        return Ok(None);
    };
    validate_asset(&asset)?;
    Ok(Some(asset))
}

#[cfg(windows)]
fn validate_asset(asset: &VelopackAsset) -> Result<(), UpdateFailure> {
    // Must match `--packId` in the release workflow.
    if !asset.PackageId.eq_ignore_ascii_case("Zeod") {
        return Err(UpdateFailure(
            "The update package does not belong to Zeod. Nothing was installed.",
        ));
    }
    if asset.Version.trim().is_empty() || asset.FileName.trim().is_empty() {
        return Err(UpdateFailure(
            "The update package was incomplete. Nothing was installed.",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn map_error(stage: Stage, error: Error) -> UpdateFailure {
    eprintln!("Zeod update {stage:?} failed: {error}");
    UpdateFailure(match (stage, error) {
        (Stage::Check, Error::Network(_)) => {
            "Zeod couldn't reach GitHub. Check your connection and try again."
        }
        (Stage::Check, _) => "Zeod couldn't check for updates. Try again in a moment.",
        (Stage::Prepare, Error::Network(_)) => {
            "The update couldn't be downloaded. Check your connection and try again."
        }
        (Stage::Prepare, _) => {
            "The update couldn't be verified or prepared. Nothing was installed."
        }
        (Stage::Schedule, _) => {
            "The update is ready, but Zeod couldn't start it. Try restarting to update again."
        }
    })
}
