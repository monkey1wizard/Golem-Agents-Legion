//! A small JSON record file read with a size limit, so a corrupt or hostile record cannot be
//! loaded whole.

use serde_json::Value;
use std::fs;
use std::path::Path;

pub(crate) const MAX_RECORD: u64 = 64 * 1024;

pub(crate) fn read_bounded(path: &Path) -> Result<Value, String> {
    let metadata = fs::metadata(path).map_err(|e| e.to_string())?;
    if metadata.len() > MAX_RECORD {
        return Err("record exceeds size limit".into());
    }
    serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}
