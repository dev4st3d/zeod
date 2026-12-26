//! Independent appearance preference; legacy settings and workspace data stay intact.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::atomic_file::{invalid_data, load_versioned_json, save_versioned_json};
use crate::theme::Appearance;

#[derive(Deserialize, Serialize)]
struct StoredAppearance {
    theme: String,
}

pub(crate) fn load(path: &Path) -> io::Result<Appearance> {
    let Some(stored) =
        load_versioned_json::<StoredAppearance>(path, 1, "Unsupported appearance version")?
    else {
        return Ok(Appearance::default());
    };
    Appearance::from_id(&stored.theme).ok_or_else(|| invalid_data("Unknown appearance"))
}

pub(crate) fn save(path: &Path, appearance: Appearance) -> io::Result<()> {
    save_versioned_json(
        path,
        1,
        &StoredAppearance {
            theme: appearance.id().to_owned(),
        },
    )
}
