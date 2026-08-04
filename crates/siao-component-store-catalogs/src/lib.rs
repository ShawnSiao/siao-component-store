//! Canonical catalog data bundled with the shared component-store source.
//!
//! Large runtime assets are intentionally not stored in this crate.  Catalog
//! entries point at immutable releases in `ShawnSiao/siao-components` and are
//! admitted to the formal v2 bundle only after their distribution evidence is
//! complete.

use siao_component_store_core::{StoreResult, catalog::CatalogDocument};

pub const CANONICAL_SOURCE_REPOSITORY: &str = "https://github.com/ShawnSiao/siao-component-store";
pub const CANONICAL_SOURCE_TAG: &str = "v0.2.0";
pub const BINARY_RELEASE_REPOSITORY: &str = "https://github.com/ShawnSiao/siao-components";

pub struct CatalogBundle;

impl CatalogBundle {
    /// Returns the currently verified common v2 catalog.
    ///
    /// Whisper CPU/Vulkan remain outside this bundle until the immutable
    /// `siao-components` archives and their installation manifests are
    /// published.  Callers must inspect the returned components before
    /// claiming a complete product catalog.
    pub fn common_v2() -> StoreResult<CatalogDocument> {
        CatalogDocument::from_json(include_bytes!(
            "../../../catalogs/common.verified.windows-x86_64.v2.json"
        ))
    }
}

pub fn common_v2() -> StoreResult<CatalogDocument> {
    CatalogBundle::common_v2()
}

#[cfg(test)]
mod tests {
    use super::*;
    use siao_component_store_core::catalog::CATALOG_SCHEMA_VERSION;

    #[test]
    fn exposes_the_canonical_verified_catalog() {
        let catalog = common_v2().expect("checked-in catalog should parse");
        assert_eq!(catalog.schema_version, CATALOG_SCHEMA_VERSION);
        assert_eq!(catalog.protocol_version, 1);
        assert_eq!(catalog.catalog_id, "common.verified.windows-x86_64.v2");
    }
}
