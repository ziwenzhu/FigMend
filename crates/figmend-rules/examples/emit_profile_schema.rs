#![deny(clippy::print_stdout)]

use std::fs;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("missing crates dir")?
        .parent()
        .ok_or("missing workspace root")?
        .to_path_buf();
    let schemas_dir = root.join("schemas");
    fs::create_dir_all(&schemas_dir)?;
    let schema_json = figmend_rules::generate_profile_json_schema();
    fs::write(schemas_dir.join("profile.schema.json"), schema_json)?;
    Ok(())
}
