//! Canonical catalog data bundled with the shared component-store source.
//!
//! Large runtime assets are intentionally not stored in this crate. Catalog
//! entries point at immutable releases in `ShawnSiao/siao-components`; the
//! checked-in common v2 bundle contains their complete distribution evidence.

use siao_component_store_core::{StoreResult, catalog::CatalogDocument};

pub const CANONICAL_SOURCE_REPOSITORY: &str = "https://github.com/ShawnSiao/siao-component-store";
pub const CANONICAL_SOURCE_TAG: &str = "v0.2.1";
pub const BINARY_RELEASE_REPOSITORY: &str = "https://github.com/ShawnSiao/siao-components";

pub struct CatalogBundle;

impl CatalogBundle {
    /// Returns the currently verified common v2 catalog.
    ///
    /// The bundle is the product-independent formal execution catalog for the
    /// Windows x86_64 common components.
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
        let runtimes = catalog
            .components
            .iter()
            .filter(|component| component.component_id == "whisper-runtime")
            .collect::<Vec<_>>();
        assert_eq!(runtimes.len(), 2);
        assert!(runtimes.iter().any(|component| {
            component.version == "1.9.1-siao.1"
                && component.variant.get("backend").map(String::as_str) == Some("cpu")
        }));
        assert!(runtimes.iter().any(|component| {
            component.version == "1.9.1-siao.1"
                && component.variant.get("backend").map(String::as_str) == Some("vulkan")
        }));
    }
}
