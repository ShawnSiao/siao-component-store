use std::{error::Error, path::PathBuf};

use siao_component_store_core::catalog::CatalogDocument;

fn main() -> Result<(), Box<dyn Error>> {
    let repository_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let common =
        CatalogDocument::from_path(repository_root.join("catalogs/common.windows-x86_64.json"))?;

    for consumer in ["siao-cut", "siao-vplay"] {
        let catalog = CatalogDocument::from_path(
            repository_root.join(format!("catalogs/{consumer}.catalog.json")),
        )?;
        catalog.validate_requirements_against(&common)?;
        println!(
            "{}: {} 个组件需求已匹配公共清单 {}",
            consumer,
            catalog.requirements.len(),
            common.catalog_id
        );
    }
    Ok(())
}
