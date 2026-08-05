pub mod catalog;
mod error;
mod hash;
pub mod install;
pub mod lease;
mod lifecycle;
pub mod location;
pub mod manifest;
pub mod migration;
pub mod operation;
pub mod store;

pub use catalog::CatalogBundle;
pub use error::{StoreError, StoreResult};
pub use install::{
    DownloadProvider, DownloadRequest, HttpDownloadProvider, InstallRequest, InstallResult,
    ProgressEvent, SourcePolicy,
};
pub use lease::{DEFAULT_LEASE_TTL_MS, Lease, RemoveResult};
pub use migration::{
    MigrationCleanupResult, MigrationProgressEvent, MigrationRequest, MigrationResult,
};
pub use operation::{OPERATION_SCHEMA_VERSION, OperationJournal, OperationState, OperationType};
pub use store::{
    ComponentState, ComponentStatus, InstallationRecord, LeasedComponent, ResolveRequest,
    ResolvedComponent, Store, StoreConfig, VerificationReport,
};

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs,
        io::{Cursor, Write},
        path::Path,
        sync::Arc,
        time::Duration,
    };

    use tempfile::tempdir;

    use crate::{
        StoreError, StoreResult,
        catalog::{
            Artifact, ArtifactKind, CATALOG_SCHEMA_VERSION, CatalogComponent, CatalogDocument,
            ComponentKind, ComponentRef, ComponentRequirement, Distribution, DistributionKind,
            FileEntry, LEGACY_CATALOG_SCHEMA_VERSION, License, PROTOCOL_VERSION, Source,
        },
        hash::file_manifest_sha256,
        install::{DownloadProvider, DownloadRequest, InstallRequest, SourcePolicy},
        location::{LocationConfig, read_config, write_config},
        manifest::{InstallationKind, StoreManifest},
        migration::MigrationRequest,
        operation::{OperationJournal, OperationState},
        store::{ComponentState, ResolveRequest, Store, StoreConfig},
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
                installed_size_bytes: None,
                distribution: None,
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
                installed_size_bytes: None,
                distribution: None,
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

    fn component_requirement(component: &ComponentRef) -> ComponentRequirement {
        ComponentRequirement {
            component_id: component.component_id.clone(),
            version: component.version.clone(),
            variant: component.variant.clone(),
            capabilities: vec!["fixture".into()],
            optional: false,
        }
    }

    fn fixture_catalog(file: &[u8], first: &[u8], second: &[u8]) -> CatalogDocument {
        CatalogDocument {
            schema_url: None,
            schema_version: LEGACY_CATALOG_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            catalog_id: "fixture.windows-x86_64".into(),
            consumer_id: None,
            base_catalog_id: None,
            components: vec![file_component(file), directory_component(first, second)],
            requirements: Vec::new(),
        }
    }

    fn v2_file_catalog(bytes: &[u8]) -> CatalogDocument {
        let installed_hash = file_hash(bytes);
        CatalogDocument {
            schema_url: None,
            schema_version: CATALOG_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            catalog_id: "fixture.v2".into(),
            consumer_id: None,
            base_catalog_id: None,
            components: vec![CatalogComponent {
                component_id: "fixture-v2".into(),
                name: "Schema v2 fixture".into(),
                description: None,
                version: "1".into(),
                kind: ComponentKind::Model,
                variant: variant(&[("platform", "windows")]),
                source: Source {
                    url: "https://example.com/source".into(),
                    revision: None,
                    contract: None,
                },
                artifact: Artifact {
                    kind: ArtifactKind::File,
                    url: None,
                    size_bytes: 0,
                    installed_size_bytes: Some(bytes.len() as u64),
                    sha256: Some(installed_hash),
                    file_manifest_sha256: None,
                    files: Vec::new(),
                    distribution: Some(Distribution {
                        kind: DistributionKind::File,
                        url: "https://example.com/fixture.bin".into(),
                        download_size_bytes: bytes.len() as u64,
                        download_sha256: file_hash(bytes),
                    }),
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
            }],
            requirements: Vec::new(),
        }
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut archive = zip::ZipWriter::new(cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (path, bytes) in entries {
            archive.start_file(*path, options).unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    fn zip_bytes_with_directory_entry(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut archive = zip::ZipWriter::new(cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        archive.add_directory("bin/", options).unwrap();
        for (path, bytes) in entries {
            archive.start_file(*path, options).unwrap();
            archive.write_all(bytes).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    fn v2_directory_catalog(archive_bytes: &[u8]) -> CatalogDocument {
        let files = vec![
            FileEntry {
                path: "bin/first.dll".into(),
                size_bytes: 5,
                sha256: file_hash(b"first"),
            },
            FileEntry {
                path: "bin/second.dll".into(),
                size_bytes: 6,
                sha256: file_hash(b"second"),
            },
        ];
        CatalogDocument {
            schema_url: None,
            schema_version: CATALOG_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            catalog_id: "fixture.archive.v2".into(),
            consumer_id: None,
            base_catalog_id: None,
            components: vec![CatalogComponent {
                component_id: "fixture-archive".into(),
                name: "Archive fixture".into(),
                description: None,
                version: "1".into(),
                kind: ComponentKind::Runtime,
                variant: variant(&[("platform", "windows")]),
                source: Source {
                    url: "https://example.com/source".into(),
                    revision: None,
                    contract: None,
                },
                artifact: Artifact {
                    kind: ArtifactKind::Directory,
                    url: None,
                    size_bytes: 0,
                    installed_size_bytes: Some(11),
                    sha256: None,
                    file_manifest_sha256: Some(file_manifest_sha256(&files)),
                    files,
                    distribution: Some(Distribution {
                        kind: DistributionKind::Archive,
                        url: "https://example.com/fixture.zip".into(),
                        download_size_bytes: archive_bytes.len() as u64,
                        download_sha256: file_hash(archive_bytes),
                    }),
                },
                licenses: vec![License {
                    spdx: "MIT".into(),
                    name: None,
                    notice_file: None,
                }],
                capabilities: vec!["runtime".into()],
                entrypoints: [("first".into(), "bin/first.dll".into())]
                    .into_iter()
                    .collect(),
                metadata: serde_json::Map::new(),
            }],
            requirements: Vec::new(),
        }
    }

    struct FixtureDownloadProvider {
        bytes: Vec<u8>,
        fail_after: Option<usize>,
        pause_operation: Option<(Store, String)>,
    }

    impl FixtureDownloadProvider {
        fn complete(bytes: &[u8]) -> Self {
            Self {
                bytes: bytes.to_vec(),
                fail_after: None,
                pause_operation: None,
            }
        }

        fn failing_after(bytes: &[u8], limit: usize) -> Self {
            Self {
                bytes: bytes.to_vec(),
                fail_after: Some(limit),
                pause_operation: None,
            }
        }

        fn pausing_on_first_chunk(bytes: &[u8], store: Store, operation_id: &str) -> Self {
            Self {
                bytes: bytes.to_vec(),
                fail_after: None,
                pause_operation: Some((store, operation_id.into())),
            }
        }
    }

    impl DownloadProvider for FixtureDownloadProvider {
        fn download(
            &self,
            request: &DownloadRequest,
            destination: &Path,
            resume_from: u64,
            progress: &mut dyn FnMut(u64) -> StoreResult<()>,
        ) -> StoreResult<()> {
            assert_eq!(request.expected_size, self.bytes.len() as u64);
            assert_eq!(request.expected_sha256, file_hash(&self.bytes));
            let offset = usize::try_from(resume_from)
                .map_err(|_| StoreError::Download("fixture offset overflow".into()))?;
            if offset > self.bytes.len() {
                return Err(StoreError::Download(
                    "fixture offset exceeds content".into(),
                ));
            }
            let mut file = if offset == 0 {
                fs::File::create(destination)?
            } else {
                fs::OpenOptions::new().append(true).open(destination)?
            };
            let end = self
                .fail_after
                .map(|limit| (offset + limit).min(self.bytes.len()))
                .unwrap_or(self.bytes.len());
            if end > offset {
                file.write_all(&self.bytes[offset..end])?;
                if let Some((store, operation_id)) = &self.pause_operation {
                    store.pause(operation_id)?;
                }
                progress(end as u64)?;
            }
            if end < self.bytes.len() {
                return Err(StoreError::Download("fixture interrupted".into()));
            }
            Ok(())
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
    fn resolve_and_acquire_uses_explicit_external_binding_and_returns_entrypoints() {
        let temp = tempdir().unwrap();
        let bytes = b"bound external fixture";
        let catalog = fixture_catalog(bytes, b"first", b"second");
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let first_path = temp.path().join("first.bin");
        let second_path = temp.path().join("second.bin");
        fs::write(&first_path, bytes).unwrap();
        fs::write(&second_path, bytes).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .register_existing_for_consumer(&component, &first_path, "siao-cut")
            .unwrap();
        let requirement = component_requirement(&component);
        let first = store
            .resolve_and_acquire(ResolveRequest::new(requirement.clone(), "siao-cut"))
            .unwrap();
        assert_eq!(
            first.entrypoints["file"],
            first_path.canonicalize().unwrap()
        );
        store.release(&first.lease.lease_id).unwrap();

        store
            .register_existing_for_consumer(&component, &second_path, "siao-cut")
            .unwrap();
        let second = store
            .resolve_and_acquire(ResolveRequest::new(requirement, "siao-cut"))
            .unwrap();
        assert_eq!(
            second.entrypoints["file"],
            second_path.canonicalize().unwrap()
        );
        let installations = store.list_installations().unwrap();
        let active = installations
            .iter()
            .filter(|installation| installation.consumers == ["siao-cut"])
            .collect::<Vec<_>>();
        assert_eq!(active.len(), 1);
        assert_eq!(
            active[0].path,
            second_path.canonicalize().unwrap().to_string_lossy()
        );
    }

    #[test]
    fn managed_reuse_atomically_binds_a_second_consumer() {
        let temp = tempdir().unwrap();
        let bytes = b"managed fixture";
        let catalog = v2_file_catalog(bytes);
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        let provider = FixtureDownloadProvider::complete(bytes);
        store
            .install_with_provider(
                InstallRequest::new(component.clone()).with_consumer("siao-cut"),
                &provider,
                None,
            )
            .unwrap();
        let lease = store
            .resolve_and_acquire(ResolveRequest::new(
                ComponentRequirement {
                    component_id: component.component_id.clone(),
                    version: component.version.clone(),
                    variant: component.variant.clone(),
                    capabilities: vec!["fixture".into()],
                    optional: false,
                },
                "siao-vplay",
            ))
            .unwrap();
        assert_eq!(lease.lease.installation, InstallationKind::Managed);
        let status = store
            .list_components()
            .unwrap()
            .into_iter()
            .find(|item| item.component_id == component.component_id)
            .unwrap();
        assert_eq!(status.consumers, vec!["siao-cut", "siao-vplay"]);
    }

    #[test]
    fn resolve_and_acquire_prefers_bound_external_over_unbound_managed() {
        let temp = tempdir().unwrap();
        let bytes = b"bound external wins";
        let catalog = v2_file_catalog(bytes);
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()).with_consumer("siao-cut"),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();

        let external = temp.path().join("vplay-external.bin");
        fs::write(&external, bytes).unwrap();
        store
            .register_existing_for_consumer(&component, &external, "siao-vplay")
            .unwrap();

        let lease = store
            .resolve_and_acquire(ResolveRequest::new(
                component_requirement(&component),
                "siao-vplay",
            ))
            .unwrap();
        assert_eq!(lease.lease.installation, InstallationKind::External);
        assert_eq!(lease.entrypoints["file"], external.canonicalize().unwrap());
    }

    #[test]
    fn resolve_and_acquire_does_not_adopt_unbound_external() {
        let temp = tempdir().unwrap();
        let bytes = b"unbound external";
        let catalog = v2_file_catalog(bytes);
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        let external = temp.path().join("unbound.bin");
        fs::write(&external, bytes).unwrap();
        store
            .register_existing(&component, &external, None)
            .unwrap();

        let error = store
            .resolve_and_acquire(ResolveRequest::new(
                component_requirement(&component),
                "siao-vplay",
            ))
            .unwrap_err();
        assert!(matches!(error, StoreError::ComponentUnavailable(_)));
    }

    #[test]
    fn stale_default_store_refuses_new_writes_after_location_cutover() {
        let temp = tempdir().unwrap();
        let location_path = temp.path().join("location.json");
        let old_root = temp.path().join("old");
        let new_root = temp.path().join("new");
        let bytes = b"stale root fixture";
        let catalog = fixture_catalog(bytes, b"first", b"second");
        write_config(
            &location_path,
            &LocationConfig::new(old_root.to_string_lossy()),
        )
        .unwrap();
        let store = Store::open(
            StoreConfig::new(&old_root, catalog.clone()).with_location_config_path(&location_path),
        )
        .unwrap();
        write_config(
            &location_path,
            &LocationConfig::new(new_root.to_string_lossy()),
        )
        .unwrap();
        let external = temp.path().join("fixture.bin");
        fs::write(&external, bytes).unwrap();
        let error = store
            .register_existing_for_consumer(
                &catalog.components[0].component_ref(),
                &external,
                "siao-cut",
            )
            .unwrap_err();
        assert!(matches!(error, StoreError::StaleStoreRoot { .. }));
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
            schema_version: LEGACY_CATALOG_SCHEMA_VERSION,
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
            schema_version: LEGACY_CATALOG_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            catalog_id: "common.windows-x86_64".into(),
            consumer_id: None,
            base_catalog_id: None,
            components: vec![component.clone()],
            requirements: Vec::new(),
        };
        let consumer = CatalogDocument {
            schema_url: None,
            schema_version: LEGACY_CATALOG_SCHEMA_VERSION,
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
        let verified_v2 =
            CatalogDocument::from_path(catalog_dir.join("common.verified.windows-x86_64.v2.json"))
                .unwrap();

        assert_eq!(common.components.len(), 8);
        assert_eq!(verified_v2.schema_version, CATALOG_SCHEMA_VERSION);
        assert_eq!(verified_v2.components.len(), 8);
        for backend in ["cpu", "vulkan"] {
            let runtime = verified_v2
                .components
                .iter()
                .find(|component| {
                    component.component_id == "whisper-runtime"
                        && component.variant.get("backend").map(String::as_str) == Some(backend)
                })
                .unwrap();
            assert_eq!(runtime.version, "1.9.1-siao.1");
            assert!(runtime.capabilities.contains(&"transcription".into()));
            assert!(
                runtime
                    .capabilities
                    .contains(&"vad_timeline.original_media".into())
            );
            assert!(runtime.capabilities.contains(&"runtime_metadata".into()));
            assert!(
                runtime
                    .metadata
                    .get("runtimeId")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|id| id == format!("siao-whisper-{backend}"))
            );
        }
        let ffmpeg = verified_v2
            .components
            .iter()
            .find(|component| component.component_id == "ffmpeg")
            .unwrap();
        assert_eq!(ffmpeg.artifact.kind, ArtifactKind::Directory);
        assert_eq!(
            ffmpeg.artifact.distribution.as_ref().unwrap().kind,
            DistributionKind::Archive
        );
        assert!(
            ffmpeg
                .entrypoints
                .get("ffmpeg")
                .unwrap()
                .contains("ffmpeg-n8.1.2-31-g8c9502e9b0-win64-lgpl-shared-8.1/")
        );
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

    #[test]
    fn catalog_v2_separates_installed_payload_from_distribution() {
        let catalog = v2_file_catalog(b"payload");
        catalog.validate().unwrap();
        let artifact = &catalog.components[0].artifact;
        assert_eq!(artifact.installed_size().unwrap(), 7);
        assert!(artifact.url.is_none());
        assert_eq!(
            artifact.distribution.as_ref().unwrap().download_size_bytes,
            7
        );

        let encoded = serde_json::to_vec(&catalog).unwrap();
        CatalogDocument::from_json(&encoded).unwrap();
    }

    #[test]
    fn rejects_v2_legacy_archive_payload_and_mismatched_distribution() {
        let mut archive_payload = v2_file_catalog(b"payload");
        archive_payload.components[0].artifact.kind = ArtifactKind::Archive;
        assert!(matches!(
            archive_payload.validate(),
            Err(StoreError::InvalidCatalog(message))
                if message.contains("artifact.kind") && message.contains("distribution.kind")
        ));

        let mut mismatched_distribution = v2_file_catalog(b"payload");
        mismatched_distribution.components[0].artifact.distribution = Some(Distribution {
            kind: DistributionKind::Archive,
            url: "https://example.com/fixture.zip".into(),
            download_size_bytes: 7,
            download_sha256: file_hash(b"payload"),
        });
        assert!(matches!(
            mismatched_distribution.validate(),
            Err(StoreError::InvalidCatalog(message))
                if message.contains("artifact.kind") && message.contains("distribution.kind")
        ));
    }

    #[test]
    fn v1_manifest_is_readable_and_upgrades_to_v2_on_write() {
        let mut manifest = StoreManifest::empty();
        manifest.schema_version = 1;
        manifest.validate().unwrap();
        manifest.upgrade_to_current();
        assert_eq!(manifest.schema_version, 2);
        manifest.validate().unwrap();
    }

    #[test]
    fn operation_journal_round_trips_without_touching_stable_manifest() {
        let temp = tempdir().unwrap();
        let catalog = fixture_catalog(b"file", b"first", b"second");
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        let staging_path = store.root().join("staging").join("install-1");
        let mut operation = OperationJournal::new_install(
            "install-1",
            component,
            staging_path,
            Some("fixture-consumer".into()),
        )
        .unwrap();

        operation.transition(OperationState::Preparing).unwrap();
        operation.transition(OperationState::Downloading).unwrap();
        operation.transition(OperationState::Paused).unwrap();
        operation.mark_recoverable("download-interrupted", "fixture interruption");
        store.write_operation(&operation).unwrap();

        let loaded = store.read_operation("install-1").unwrap();
        assert_eq!(loaded.state, OperationState::Recoverable);
        assert_eq!(store.list_recoverable_operations().unwrap().len(), 1);

        operation.transition(OperationState::Downloading).unwrap();
        operation.transition(OperationState::Cancelled).unwrap();
        store.write_operation(&operation).unwrap();
        assert!(store.list_recoverable_operations().unwrap().is_empty());

        let manifest: StoreManifest =
            serde_json::from_slice(&fs::read(store.manifest_path()).unwrap()).unwrap();
        assert!(manifest.entries.is_empty());
    }

    #[test]
    fn operation_provenance_rejects_a_foreign_catalog_without_rewriting_it() {
        let temp = tempdir().unwrap();
        let catalog = v2_file_catalog(b"provenance");
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        let mut operation = OperationJournal::new_install(
            "foreign-operation",
            component,
            store.root().join("staging").join("foreign-operation"),
            Some("siao-cut".into()),
        )
        .unwrap();
        operation.catalog_id = Some("foreign.catalog".into());
        operation.catalog_digest = Some("0".repeat(64));
        operation.component_identity_hash = Some("0".repeat(64));
        operation.owner_id = Some("pid-1".into());
        operation.owner_process_id = Some(1);
        store.write_operation(&operation).unwrap();
        let before = fs::read(store.operation_path("foreign-operation").unwrap()).unwrap();
        let error = store.ensure_operation_compatible(&operation).unwrap_err();
        assert!(matches!(
            error,
            StoreError::ForeignOrIncompatibleOperation(_)
        ));
        let after = fs::read(store.operation_path("foreign-operation").unwrap()).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn installs_a_catalog_file_atomically_and_reuses_verified_package() {
        let temp = tempdir().unwrap();
        let bytes = b"managed payload";
        let catalog = v2_file_catalog(bytes);
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        let provider = FixtureDownloadProvider::complete(bytes);
        let result = store
            .install_with_provider(
                InstallRequest::new(component.clone()).with_consumer("fixture-consumer"),
                &provider,
                None,
            )
            .unwrap();

        assert!(!result.reused_existing);
        assert!(result.payload_path.is_file());
        assert_eq!(fs::read(&result.payload_path).unwrap(), bytes);
        let status = store.list_components().unwrap().remove(0);
        assert_eq!(status.state, ComponentState::Verified);
        assert_eq!(status.consumers, vec!["fixture-consumer"]);

        let second = store
            .install_with_provider(InstallRequest::new(component), &provider, None)
            .unwrap();
        assert!(second.reused_existing);
        assert!(second.operation_id.is_none());
        assert_eq!(store.list_recoverable_operations().unwrap().len(), 0);
    }

    #[test]
    fn installs_and_verifies_a_zip_payload_without_allowing_extra_files() {
        let archive = zip_bytes_with_directory_entry(&[
            ("bin/first.dll", b"first"),
            ("bin/second.dll", b"second"),
        ]);
        let catalog = v2_directory_catalog(&archive);
        let temp = tempdir().unwrap();
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let provider = FixtureDownloadProvider::complete(&archive);
        let result = store
            .install_with_provider(
                InstallRequest::new(catalog.components[0].component_ref()),
                &provider,
                None,
            )
            .unwrap();
        assert!(result.payload_path.join("bin/first.dll").is_file());
        assert!(result.payload_path.join("bin/second.dll").is_file());

        let extra_archive = zip_bytes(&[
            ("bin/first.dll", b"first"),
            ("bin/second.dll", b"second"),
            ("extra.dll", b"extra"),
        ]);
        let extra_catalog = v2_directory_catalog(&extra_archive);
        let extra_store = Store::open(StoreConfig::new(
            temp.path().join("extra-root"),
            extra_catalog.clone(),
        ))
        .unwrap();
        let error = extra_store
            .install_with_provider(
                InstallRequest::new(extra_catalog.components[0].component_ref()),
                &FixtureDownloadProvider::complete(&extra_archive),
                None,
            )
            .unwrap_err();
        assert!(matches!(error, StoreError::InvalidArchive(_)));
        assert!(
            extra_store
                .list_components()
                .unwrap()
                .into_iter()
                .all(|status| status.state == ComponentState::NotInstalled)
        );
    }

    #[test]
    fn rejects_archive_path_traversal_and_catalog_url_override() {
        let archive = zip_bytes(&[("../escape.dll", b"escape")]);
        let catalog = v2_directory_catalog(&archive);
        let temp = tempdir().unwrap();
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let error = store
            .install_with_provider(
                InstallRequest::new(catalog.components[0].component_ref()),
                &FixtureDownloadProvider::complete(&archive),
                None,
            )
            .unwrap_err();
        assert!(matches!(error, StoreError::InvalidArchive(_)));

        let mut request = InstallRequest::new(catalog.components[0].component_ref());
        request.source_policy = SourcePolicy::Url("https://untrusted.example/file.zip".into());
        let error = store
            .install_with_provider(request, &FixtureDownloadProvider::complete(&archive), None)
            .unwrap_err();
        assert!(matches!(error, StoreError::InvalidInstall(_)));
    }

    #[test]
    fn resumes_a_partial_download_without_polluting_manifest() {
        let temp = tempdir().unwrap();
        let bytes = b"resumable payload";
        let catalog = v2_file_catalog(bytes);
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        let operation_id = "resume-install-1";
        let mut request = InstallRequest::new(component.clone());
        request.operation_id = Some(operation_id.into());
        let error = store
            .install_with_provider(
                request,
                &FixtureDownloadProvider::failing_after(bytes, 4),
                None,
            )
            .unwrap_err();
        assert!(matches!(error, StoreError::Download(_)));
        assert_eq!(
            store.operation_status(operation_id).unwrap().state,
            OperationState::Recoverable
        );
        assert!(store.read_manifest().unwrap().entries.is_empty());

        let result = store
            .install_with_provider(
                InstallRequest::new(component).reusing_staging(operation_id),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();
        assert!(result.payload_path.is_file());
        assert_eq!(
            store.operation_status(operation_id).unwrap().state,
            OperationState::Completed
        );
    }

    #[test]
    fn pause_and_resume_leave_partial_download_in_staging() {
        let temp = tempdir().unwrap();
        let bytes = b"pause payload";
        let catalog = v2_file_catalog(bytes);
        let store =
            Store::open(StoreConfig::new(temp.path().join("root"), catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        let operation_id = "pause-install-1";
        let mut request = InstallRequest::new(component.clone());
        request.operation_id = Some(operation_id.into());
        let error = store
            .install_with_provider(
                request,
                &FixtureDownloadProvider::pausing_on_first_chunk(
                    bytes,
                    store.clone(),
                    operation_id,
                ),
                None,
            )
            .unwrap_err();
        assert!(matches!(error, StoreError::OperationPaused(_)));
        assert_eq!(
            store.operation_status(operation_id).unwrap().state,
            OperationState::Paused
        );
        let result = store
            .install_with_provider(
                InstallRequest::new(component).reusing_staging(operation_id),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();
        assert!(result.payload_path.is_file());
    }

    #[test]
    fn migrates_managed_packages_and_preserves_external_paths_and_old_root() {
        let temp = tempdir().unwrap();
        let bytes = b"migration payload";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let target_root = temp.path().join("target-root");
        let location_path = temp.path().join("location.json");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();
        let external_path = temp.path().join("external.bin");
        fs::write(&external_path, bytes).unwrap();
        let external_path_string = external_path.canonicalize().unwrap();
        store
            .register_existing(&component, &external_path, Some("external-consumer"))
            .unwrap();

        let result = store
            .migrate_root(
                MigrationRequest::new(&target_root)
                    .with_location_config_path(&location_path)
                    .with_operation_id("migration-1"),
                None,
            )
            .unwrap();
        assert_eq!(result.source_root, source_root);
        assert_eq!(result.target_root, target_root);
        assert!(source_root.is_dir());
        assert!(target_root.is_dir());
        assert_eq!(
            read_config(&location_path).unwrap().unwrap().root_path,
            target_root.to_string_lossy()
        );

        let migrated = Store::open(StoreConfig::new(&target_root, catalog.clone())).unwrap();
        let requirement = ComponentRequirement {
            component_id: component.component_id.clone(),
            version: component.version.clone(),
            variant: component.variant.clone(),
            capabilities: vec!["fixture".into()],
            optional: false,
        };
        let resolved = migrated.resolve(&requirement).unwrap();
        assert!(resolved.root_path.is_file());
        let migrated_manifest = migrated.read_manifest().unwrap();
        assert!(migrated_manifest.entries.iter().any(|entry| {
            entry.external_path.as_deref() == Some(external_path_string.to_string_lossy().as_ref())
        }));
        assert_eq!(
            store.operation_status("migration-1").unwrap().state,
            OperationState::Completed
        );
        assert!(source_root.join("packages").join("fixture-v2").is_dir());
    }

    #[test]
    fn rejects_nested_or_non_empty_migration_targets_without_touching_source() {
        let temp = tempdir().unwrap();
        let bytes = b"migration guard";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let store = Store::open(StoreConfig::new(&source_root, catalog)).unwrap();
        let nested_target = source_root.join("nested-target");
        let error = store
            .migrate_root(MigrationRequest::new(&nested_target), None)
            .unwrap_err();
        assert!(matches!(error, StoreError::InvalidLocation(_)));

        let non_empty_target = temp.path().join("non-empty-target");
        fs::create_dir_all(&non_empty_target).unwrap();
        fs::write(non_empty_target.join("keep.txt"), b"keep").unwrap();
        let error = store
            .migrate_root(MigrationRequest::new(&non_empty_target), None)
            .unwrap_err();
        assert!(matches!(error, StoreError::InvalidLocation(_)));
        assert!(source_root.join("store-manifest.json").is_file());
        assert!(non_empty_target.join("keep.txt").is_file());
    }

    #[test]
    fn migration_failure_before_switch_keeps_source_usable_and_marks_recovery() {
        let temp = tempdir().unwrap();
        let bytes = b"migration failure";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let target_root = temp.path().join("target-root");
        let config_parent = temp.path().join("config-parent");
        fs::write(&config_parent, b"not a directory").unwrap();
        let config_path = config_parent.join("location.json");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();

        let error = store
            .migrate_root(
                MigrationRequest::new(&target_root)
                    .with_location_config_path(&config_path)
                    .with_operation_id("migration-failure"),
                None,
            )
            .unwrap_err();
        assert!(matches!(error, StoreError::FileSystem(_)));
        assert!(source_root.join("packages").join("fixture-v2").is_dir());
        assert!(target_root.join("packages").join("fixture-v2").is_dir());
        assert_eq!(
            store.operation_status("migration-failure").unwrap().state,
            OperationState::Recoverable
        );
        let source_again = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        assert!(
            source_again
                .resolve(&component_requirement(&component))
                .is_ok()
        );
        let target_again = Store::open(StoreConfig::new(&target_root, catalog)).unwrap();
        assert_eq!(
            target_again
                .operation_status("migration-failure")
                .unwrap()
                .state,
            OperationState::Recoverable
        );
    }

    #[test]
    fn resumes_a_recoverable_migration_with_the_same_operation_id() {
        let temp = tempdir().unwrap();
        let bytes = b"migration resume";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let target_root = temp.path().join("target-root");
        let config_parent = temp.path().join("config-parent");
        fs::write(&config_parent, b"not a directory").unwrap();
        let config_path = config_parent.join("location.json");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();

        assert!(
            store
                .migrate_root(
                    MigrationRequest::new(&target_root)
                        .with_location_config_path(&config_path)
                        .with_operation_id("migration-resume"),
                    None,
                )
                .is_err()
        );
        assert_eq!(
            store.operation_status("migration-resume").unwrap().state,
            OperationState::Recoverable
        );
        assert!(target_root.join("packages").join("fixture-v2").is_dir());

        fs::remove_file(&config_parent).unwrap();
        fs::create_dir_all(&config_parent).unwrap();
        let result = store.resume_migration("migration-resume", None).unwrap();
        assert_eq!(result.target_root, target_root);
        assert_eq!(
            read_config(&config_path).unwrap().unwrap().root_path,
            target_root.to_string_lossy()
        );
        assert_eq!(
            store.operation_status("migration-resume").unwrap().state,
            OperationState::Completed
        );
        let target_operation =
            OperationJournal::read(target_root.join("operations").join("migration-resume.json"))
                .unwrap();
        assert_eq!(target_operation.state, OperationState::Completed);
        let migrated = Store::open(StoreConfig::new(&target_root, catalog)).unwrap();
        assert!(migrated.resolve(&component_requirement(&component)).is_ok());
    }

    #[test]
    fn migration_resume_rejects_unknown_target_content() {
        let temp = tempdir().unwrap();
        let bytes = b"migration resume guard";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let target_root = temp.path().join("target-root");
        let config_parent = temp.path().join("config-parent");
        fs::write(&config_parent, b"not a directory").unwrap();
        let config_path = config_parent.join("location.json");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();
        assert!(
            store
                .migrate_root(
                    MigrationRequest::new(&target_root)
                        .with_location_config_path(&config_path)
                        .with_operation_id("migration-resume-guard"),
                    None,
                )
                .is_err()
        );
        fs::write(target_root.join("unexpected.txt"), b"conflict").unwrap();
        fs::remove_file(&config_parent).unwrap();
        fs::create_dir_all(&config_parent).unwrap();
        assert!(matches!(
            store.resume_migration("migration-resume-guard", None),
            Err(StoreError::InvalidLocation(_))
        ));
        assert_eq!(
            store
                .operation_status("migration-resume-guard")
                .unwrap()
                .state,
            OperationState::Recoverable
        );
        assert!(store.resolve(&component_requirement(&component)).is_ok());
    }

    #[test]
    fn migration_recovery_completes_both_journals_after_location_switch() {
        let temp = tempdir().unwrap();
        let bytes = b"migration recovery";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let target_root = temp.path().join("target-root");
        let location_path = temp.path().join("location.json");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();
        store
            .migrate_root(
                MigrationRequest::new(&target_root)
                    .with_location_config_path(&location_path)
                    .with_operation_id("migration-complete"),
                None,
            )
            .unwrap();

        let mut interrupted =
            OperationJournal::new_migration("migration-interrupted", &source_root, &target_root)
                .unwrap();
        interrupted.location_config_path = Some(location_path.to_string_lossy().into_owned());
        interrupted.catalog_id = Some(catalog.catalog_id.clone());
        interrupted.catalog_digest = Some(catalog.digest().unwrap());
        interrupted.owner_id = Some(format!("pid-{}", std::process::id()));
        interrupted.owner_process_id = Some(std::process::id());
        interrupted.total_bytes = Some(bytes.len() as u64);
        interrupted.transition(OperationState::Preparing).unwrap();
        interrupted.transition(OperationState::Extracting).unwrap();
        interrupted
            .transition(OperationState::VerifyingPayload)
            .unwrap();
        interrupted.transition(OperationState::Committing).unwrap();
        store.write_operation(&interrupted).unwrap();
        let migrated = Store::open(StoreConfig::new(&target_root, catalog.clone())).unwrap();
        migrated.write_operation(&interrupted).unwrap();

        let reopened_source = Store::open(StoreConfig::new(&source_root, catalog)).unwrap();
        assert_eq!(
            reopened_source
                .operation_status("migration-interrupted")
                .unwrap()
                .state,
            OperationState::Completed
        );
        assert_eq!(
            migrated
                .operation_status("migration-interrupted")
                .unwrap()
                .state,
            OperationState::Completed
        );
    }

    #[test]
    fn cleanup_migration_source_is_guarded_and_idempotent() {
        let temp = tempdir().unwrap();
        let bytes = b"migration cleanup";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let target_root = temp.path().join("target-root");
        let location_path = temp.path().join("location.json");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();
        store
            .migrate_root(
                MigrationRequest::new(&target_root)
                    .with_location_config_path(&location_path)
                    .with_operation_id("migration-cleanup"),
                None,
            )
            .unwrap();
        let migrated = Store::open(StoreConfig::new(&target_root, catalog)).unwrap();
        let lease = migrated.acquire("cleanup-test", &component).unwrap();
        assert!(matches!(
            migrated.cleanup_migration_source("migration-cleanup"),
            Err(StoreError::InvalidOperation(_))
        ));
        assert!(source_root.is_dir());
        migrated.release(&lease.lease_id).unwrap();

        let first = migrated
            .cleanup_migration_source("migration-cleanup")
            .unwrap();
        assert!(first.removed);
        assert!(!source_root.exists());
        assert!(migrated.resolve(&component_requirement(&component)).is_ok());
        let second = migrated
            .cleanup_migration_source("migration-cleanup")
            .unwrap();
        assert!(!second.removed);
        assert_eq!(second.source_root, source_root);
    }

    #[test]
    fn managed_references_and_leases_guard_removal_until_both_are_released() {
        let temp = tempdir().unwrap();
        let bytes = b"lifecycle managed";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        let install = store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();

        let first_lease = store.acquire("consumer-a", &component).unwrap();
        let heartbeat = store.heartbeat(&first_lease.lease_id).unwrap();
        assert_eq!(heartbeat.lease_id, first_lease.lease_id);
        let second_lease = store.acquire("consumer-a", &component).unwrap();
        assert_ne!(first_lease.lease_id, second_lease.lease_id);
        assert_eq!(store.list_leases().unwrap().len(), 2);
        assert!(matches!(
            store.remove_if_unused(&component),
            Err(StoreError::ComponentInUse(_))
        ));

        assert_eq!(store.release_consumer("consumer-a", &component).unwrap(), 1);
        assert!(matches!(
            store.remove_if_unused(&component),
            Err(StoreError::ComponentInUse(_))
        ));
        store.release(&first_lease.lease_id).unwrap();
        store.release(&second_lease.lease_id).unwrap();
        assert!(store.list_leases().unwrap().is_empty());
        let removed = store.remove_if_unused(&component).unwrap();
        assert_eq!(removed.removed_managed_packages.len(), 1);
        assert!(
            !source_root
                .join("packages")
                .join(&component.component_id)
                .join(install.identity_hash)
                .exists()
        );
    }

    #[test]
    fn expired_lease_is_reaped_and_external_unregister_does_not_delete_file() {
        let temp = tempdir().unwrap();
        let bytes = b"lifecycle external";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        let external_path = temp.path().join("external.bin");
        fs::write(&external_path, bytes).unwrap();
        store
            .register_existing(&component, &external_path, None)
            .unwrap();

        let lease = store
            .acquire_with_ttl("external-consumer", &component, 1)
            .unwrap();
        std::thread::sleep(Duration::from_millis(10));
        assert!(store.list_leases().unwrap().is_empty());
        assert_eq!(
            store
                .release_consumer("external-consumer", &component)
                .unwrap(),
            1
        );
        assert!(
            store
                .unregister_external(&component, &external_path)
                .unwrap()
        );
        assert!(external_path.is_file());
        assert!(store.list_leases().unwrap().is_empty());
        assert!(store.release(&lease.lease_id).is_ok());
    }

    #[test]
    fn concurrent_acquire_creates_distinct_leases_and_one_persistent_reference() {
        let temp = tempdir().unwrap();
        let bytes = b"lifecycle concurrent";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();
        let store = Arc::new(store);
        let first_store = Arc::clone(&store);
        let first_component = component.clone();
        let first = std::thread::spawn(move || {
            first_store.acquire("concurrent-consumer", &first_component)
        });
        let second_store = Arc::clone(&store);
        let second_component = component.clone();
        let second = std::thread::spawn(move || {
            second_store.acquire("concurrent-consumer", &second_component)
        });
        let first = first.join().unwrap().unwrap();
        let second = second.join().unwrap().unwrap();
        assert_ne!(first.lease_id, second.lease_id);
        assert_eq!(store.list_leases().unwrap().len(), 2);
        let manifest = store.read_manifest().unwrap();
        let entry = manifest.find_for(&component).next().unwrap();
        assert_eq!(entry.consumers, vec!["concurrent-consumer"]);
    }

    #[test]
    fn active_lease_blocks_root_migration() {
        let temp = tempdir().unwrap();
        let bytes = b"lifecycle migration";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let target_root = temp.path().join("target-root");
        let store = Store::open(StoreConfig::new(&source_root, catalog.clone())).unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();
        let lease = store.acquire("migration-consumer", &component).unwrap();
        assert!(matches!(
            store.migrate_root(MigrationRequest::new(&target_root), None),
            Err(StoreError::InvalidOperation(_))
        ));
        store.release(&lease.lease_id).unwrap();
        store
            .release_consumer("migration-consumer", &component)
            .unwrap();
        assert!(
            store
                .migrate_root(MigrationRequest::new(&target_root), None)
                .is_ok()
        );
    }

    #[test]
    fn migration_with_location_config_completes_after_cutover() {
        let temp = tempdir().unwrap();
        let bytes = b"migration explicit location";
        let catalog = v2_file_catalog(bytes);
        let source_root = temp.path().join("source-root");
        let target_root = temp.path().join("target-root");
        let location_path = temp.path().join("location.json");
        write_config(
            &location_path,
            &LocationConfig::new(source_root.to_string_lossy()),
        )
        .unwrap();
        let store = Store::open(
            StoreConfig::new(&source_root, catalog.clone())
                .with_location_config_path(&location_path),
        )
        .unwrap();
        let component = catalog.components[0].component_ref();
        store
            .install_with_provider(
                InstallRequest::new(component.clone()),
                &FixtureDownloadProvider::complete(bytes),
                None,
            )
            .unwrap();

        let result = store
            .migrate_root(
                MigrationRequest::new(&target_root)
                    .with_location_config_path(&location_path)
                    .with_operation_id("migration-explicit-location"),
                None,
            )
            .unwrap();
        assert_eq!(result.target_root, target_root);
        let migrated = Store::open(
            StoreConfig::new(&target_root, catalog).with_location_config_path(&location_path),
        )
        .unwrap();
        assert_eq!(
            migrated
                .operation_status("migration-explicit-location")
                .unwrap()
                .state,
            OperationState::Completed
        );
    }
}
