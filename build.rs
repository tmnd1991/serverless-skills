//! Generates the Rust types of `skillset.yaml` from its JSON Schema, which is
//! the source of truth for the format.

use std::{error::Error, fs, path::Path};

const SCHEMA: &str = "schemas/skillset.v1.schema.json";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={SCHEMA}");
    let schema = serde_json::from_str(&fs::read_to_string(SCHEMA)?)?;
    let mut types = typify::TypeSpace::new(&typify::TypeSpaceSettings::default());
    types.add_root_schema(schema)?;
    let code = prettyplease::unparse(&syn::parse2(types.to_stream()?)?);
    let out = std::env::var("OUT_DIR")?;
    fs::write(Path::new(&out).join("skillset_manifest.rs"), code)?;
    Ok(())
}
