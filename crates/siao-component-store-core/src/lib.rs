pub mod catalog;
mod error;
mod hash;
pub mod location;
pub mod manifest;
pub mod store;

pub use error::{StoreError, StoreResult};
pub use store::{
    ComponentState, ComponentStatus, ResolvedComponent, Store, StoreConfig, VerificationReport,
};

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, path::Path};

    use tempfile::tempdir;

    use crate::{
        catalog::{
            Artifact, ArtifactKind, CatalogComponent, CatalogDocument, ComponentKind,
            ComponentRequirement, FileEntry, License, PROTOCOL_VERSION, SCHEMA_VERSION, Source,
        },
        hash::file_manifest_sha256,
        location::{LocationConfig, read_config, write_config},
        store::{ComponentState, Store, StoreConfig},
    };

    fn variant(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect()
    }

    fn file_hash(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(bytes))
    }

    fn file_component(bytes: &[u8]) -> CatalogComponent {
        let hash = file_hash(bytes);
        CatalogComponent {
            component_id: "fixture-file".into(),
            name: "Fixture file".into(),
            description: None,
            version: "1".into(),
            kind: ComponentKind::Model,
            variant: variant(&[("platform", "windows"), ("architecture", "x86_64")]),
            source: Source {
                url: "https://example.com/fixture".into(),
                revision: None,
                contract: None,
            },
            artifact: Artifact {
                kind: ArtifactKind::File,
                url: Some("https://example.com/fixture.bin".into()),
                size_bytes: bytes.len() as u64,
                sha256: Some(hash),
                file_manifest_sha256: None,
                files: Vec::new(),
            },
            licenses: vec![License {
                spdx: "MIT".into(),
                name: None,
                notice_file: None,
            }],
            capabilities: vec!["fixture".into()],
            entrypoints: [("file".into(), "fixture.bin".into())]
                .into_iter()
                .collect(),
            metadata: serde_json::Map::new(),
        }
    }

    fn directory_component(first: &[u8], second: &[u8]) -> CatalogComponent {
        let files = vec![
            FileEntry {
                path: "bin/first.dll".into(),
                size_bytes: first.len() as u64,
                sha256: file_hash(first),
            },
            FileEntry {
                path: "bin/second.dll".into(),
                size_bytes: second.len() as u64,
                sha256: file_hash(second),
            },
        ];
        CatalogComponent {
            component_id: "fixture-runtime".into(),
            name: "Fixture runtime".into(),
            description: None,
            version: "1".into(),
            kind: ComponentKind::Runtime,
            variant: variant(&[
                ("platform", "windows"),
                ("architecture", "x86_64"),
                ("backend", "cpu"),
            ]),
            source: Source {
                url: "https://example.com/runtime".into(),
                revision: Some("fixture".into()),
                contract: None,
            },
            artifact: Artifact {
                kind: ArtifactKind::Directory,
                url: None,
                size_bytes: (first.len() + second.len()) as u64,
                sha256: None,
                file_manifest_sha256: Some(file_manifest_sha256(&files)),
                files,
            },
            licenses: vec![License {
                spdx: "MIT".into(),
                name: None,
                notice_file: None,
            }],
            capabilities: vec!["runtime".into(), "fixture".into()],
            entrypoints: [
                ("first".into(), "bin/first.dll".into()),
                ("second".into(), "bin/second.dll".into()),
            ]
            .into_iter()
            .collect(),
            metadata: serde_json::Map::new(),
        }
    }

    fn fixture_catalog(file: &[u8], first: &[u8], second: &[u8]) -> CatalogDocument {
        CatalogDocument {
            schema_url: None,
            schema_version: SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            catalog_id: "fixture.windows-x86_64".into(),
            consumer_id: None,
            base_catalog_id: None,
            components: vec![file_component(file), directory_component(first, second)],
            requirements: Vec::new(),
        }
    }

    #[test]
    fn registers_verifies_and_resolves_an_external_file() {
        let temp = tempdir().unwrap();
        let bytes = b"verified fixture";
        let catalog = fixture_catalog(bytes, b"first", b"second");
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let file_path = temp.path().join("fixture.bin");
        fs::write(&file_path, bytes).unwrap();
        let component = catalog.components[0].component_ref();

        let status = store
            .register_existing(&component, &file_path, Some("siao-cut"))
            .unwrap();
        assert_eq!(status.state, ComponentState::Verified);
        assert_eq!(status.consumers, vec!["siao-cut"]);

        let requirement = ComponentRequirement {
            component_id: component.component_id.clone(),
            version: component.version.clone(),
            variant: component.variant.clone(),
            capabilities: vec!["fixture".into()],
            optional: false,
        };
        let resolved = store.resolve(&requirement).unwrap();
        assert_eq!(
            resolved.entrypoints["file"],
            file_path.canonicalize().unwrap()
        );

        fs::write(&file_path, b"changed").unwrap();
        let report = store.verify(&component).unwrap();
        assert_eq!(report.state, ComponentState::Failed);
        assert!(store.resolve(&requirement).is_err());
    }

    #[test]
    fn registers_and_resolves_a_verified_directory_manifest() {
        let temp = tempdir().unwrap();
        let catalog = fixture_catalog(b"file", b"first", b"second");
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let runtime = temp.path().join("runtime");
        fs::create_dir_all(runtime.join("bin")).unwrap();
        fs::write(runtime.join("bin/first.dll"), b"first").unwrap();
        fs::write(runtime.join("bin/second.dll"), b"second").unwrap();
        let component = catalog.components[1].component_ref();

        let status = store
            .register_existing(&component, &runtime, Some("siao-vplay"))
            .unwrap();
        assert_eq!(status.state, ComponentState::Verified);
        let requirement = ComponentRequirement {
            component_id: component.component_id.clone(),
            version: component.version.clone(),
            variant: component.variant.clone(),
            capabilities: vec!["runtime".into()],
            optional: false,
        };
        let resolved = store.resolve(&requirement).unwrap();
        assert_eq!(
            resolved.entrypoints["first"],
            runtime.join("bin/first.dll").canonicalize().unwrap()
        );

        fs::write(runtime.join("extra.dll"), b"unexpected").unwrap();
        let report = store.verify(&component).unwrap();
        assert_eq!(report.state, ComponentState::Failed);
        assert!(report.details.iter().any(|detail| detail.contains("多出")));
    }

    #[test]
    fn rejects_unsafe_catalog_paths() {
        let mut component = file_component(b"file");
        component
            .entrypoints
            .insert("escape".into(), "../outside.exe".into());
        let catalog = CatalogDocument {
            schema_url: None,
            schema_version: SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            catalog_id: "fixture.windows-x86_64".into(),
            consumer_id: None,
            base_catalog_id: None,
            components: vec![component],
            requirements: Vec::new(),
        };
        assert!(catalog.validate().is_err());
    }

    #[test]
    fn location_config_round_trips_and_rejects_relative_roots() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("location.json");
        let config = LocationConfig::new(temp.path().join("store").to_string_lossy());
        write_config(&path, &config).unwrap();
        assert_eq!(
            read_config(&path).unwrap().unwrap().root_path,
            config.root_path
        );
        assert!(LocationConfig::new("relative/store").validate().is_err());
    }

    #[test]
    fn consumer_catalog_requirements_must_match_the_common_catalog() {
        let component = file_component(b"file");
        let common = CatalogDocument {
            schema_url: None,
            schema_version: SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            catalog_id: "common.windows-x86_64".into(),
            consumer_id: None,
            base_catalog_id: None,
            components: vec![component.clone()],
            requirements: Vec::new(),
        };
        let consumer = CatalogDocument {
            schema_url: None,
            schema_version: SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            catalog_id: "siao-cut.windows-x86_64".into(),
            consumer_id: Some("siao-cut".into()),
            base_catalog_id: Some(common.catalog_id.clone()),
            components: Vec::new(),
            requirements: vec![ComponentRequirement {
                component_id: component.component_id,
                version: component.version,
                variant: component.variant,
                capabilities: vec!["fixture".into()],
                optional: false,
            }],
        };
        consumer.validate_requirements_against(&common).unwrap();
    }

    #[test]
    fn checked_in_catalogs_validate_and_match_the_common_catalog() {
        let catalog_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalogs");
        let common =
            CatalogDocument::from_path(catalog_dir.join("common.windows-x86_64.json")).unwrap();
        let siao_cut =
            CatalogDocument::from_path(catalog_dir.join("siao-cut.catalog.json")).unwrap();
        let siao_vplay =
            CatalogDocument::from_path(catalog_dir.join("siao-vplay.catalog.json")).unwrap();

        assert_eq!(common.components.len(), 8);
        assert_eq!(siao_cut.requirements.len(), 8);
        assert_eq!(siao_vplay.requirements.len(), 7);
        assert!(common.components.iter().any(|component| {
            component.component_id == "whisper-runtime"
                && component.variant.get("backend") == Some(&"cpu".to_owned())
        }));
        assert!(common.components.iter().any(|component| {
            component.component_id == "whisper-runtime"
                && component.variant.get("backend") == Some(&"vulkan".to_owned())
        }));
        siao_cut.validate_requirements_against(&common).unwrap();
        siao_vplay.validate_requirements_against(&common).unwrap();
    }
}
