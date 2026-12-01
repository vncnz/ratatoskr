use std::fs;
use std::io::Write;
use std::path::Path;

use crate::SystemStats;

pub fn write_atomic<P: AsRef<Path>>(path: P, stats: &SystemStats) -> std::io::Result<()> {
    let path = path.as_ref();
    let tmp_path = path.with_extension("tmp");
    let json = serde_json::to_vec(stats).map_err(std::io::Error::other)?;

    let mut file = fs::File::create(&tmp_path)?;
    file.write_all(&json)?;
    file.flush()?;
    fs::rename(tmp_path, path)
}
