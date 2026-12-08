//! Independent appearance preference; legacy settings and workspace data stay intact.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::atomic_file::{invalid_data, load_json, save_json};
use crate::theme::Appearance;

#[derive(Deserialize, Serialize)]
struct StoredAppearance {
    version: u32,
    theme: String,
}

pub(crate) fn load(path: &Path) -> io::Result<Appearance> {
    let Some(stored) = load_json::<StoredAppearance>(path)? else {
        return Ok(Appearance::default());
    };
    if stored.version != 1 {
        return Err(invalid_data("Unsupported appearance version"));
    }
    Appearance::from_id(&stored.theme).ok_or_else(|| invalid_data("Unknown appearance"))
}

pub(crate) fn save(path: &Path, appearance: Appearance) -> io::Result<()> {
    save_json(
        path,
        &StoredAppearance {
            version: 1,
            theme: appearance.id().to_owned(),
        },
    )
}
