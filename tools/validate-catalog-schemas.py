from __future__ import annotations

import json
from pathlib import Path

from jsonschema import Draft202012Validator


ROOT = Path(__file__).resolve().parents[1]
SCHEMA_DIR = ROOT / "schemas"
CATALOG_DIR = ROOT / "catalogs"
NON_CATALOG_JSON = {"component-admission.v1.json"}


def read_json(path: Path) -> object:
    return json.loads(path.read_text(encoding="utf-8"))


def v2_catalog_fixture() -> dict[str, object]:
    return {
        "schemaVersion": 2,
        "protocolVersion": 1,
        "catalogId": "fixture.v2",
        "components": [
            {
                "componentId": "fixture-model",
                "name": "Schema v2 fixture",
                "version": "1",
                "kind": "model",
                "variant": {"platform": "windows"},
                "source": {"url": "https://example.com/source"},
                "artifact": {
                    "kind": "file",
                    "installedSizeBytes": 4,
                    "sha256": "00" * 32,
                    "distribution": {
                        "kind": "file",
                        "url": "https://example.com/fixture.bin",
                        "downloadSizeBytes": 4,
                        "downloadSha256": "11" * 32,
                    },
                },
                "licenses": [{"spdx": "MIT"}],
                "capabilities": ["fixture"],
                "entrypoints": {"model": "fixture.bin"},
            }
        ],
        "requirements": [],
    }


def validate_instance(
    validator: Draft202012Validator, instance: object, path: Path
) -> None:
    errors = sorted(validator.iter_errors(instance), key=lambda error: list(error.path))
    if errors:
        messages = "\n".join(f"{path}: {error.message}" for error in errors)
        raise SystemExit(messages)


def assert_invalid(
    validator: Draft202012Validator, instance: object, description: str
) -> None:
    if not list(validator.iter_errors(instance)):
        raise SystemExit(f"schema-negative-fixture-accepted: {description}")


def main() -> None:
    schemas = {}
    for schema_path in sorted(SCHEMA_DIR.glob("*.schema.json")):
        schema = read_json(schema_path)
        Draft202012Validator.check_schema(schema)
        schemas[schema_path.name] = schema
        print(f"schema-valid: {schema_path}")

    catalog_validator = Draft202012Validator(schemas["catalog.schema.json"])
    for catalog_path in sorted(CATALOG_DIR.glob("*.json")):
        if catalog_path.name in NON_CATALOG_JSON:
            continue
        validate_instance(catalog_validator, read_json(catalog_path), catalog_path)
        print(f"catalog-schema-valid: {catalog_path}")

    manifest_validator = Draft202012Validator(schemas["store-manifest.schema.json"])
    validate_instance(
        manifest_validator,
        {"schemaVersion": 1, "protocolVersion": 1, "entries": []},
        SCHEMA_DIR / "store-manifest.schema.json",
    )
    location_validator = Draft202012Validator(schemas["location-config.schema.json"])
    validate_instance(
        location_validator,
        {"schemaVersion": 1, "protocolVersion": 1, "rootPath": r"C:\Siao\component-store"},
        SCHEMA_DIR / "location-config.schema.json",
    )
    operation_validator = Draft202012Validator(
        schemas["operation-journal.schema.json"]
    )
    validate_instance(
        operation_validator,
        {
            "schemaVersion": 1,
            "protocolVersion": 1,
            "operationId": "fixture-install-1",
            "operationType": "install",
            "state": "queued",
            "component": {
                "componentId": "fixture-model",
                "version": "1",
                "variant": {"platform": "windows"},
            },
            "stagingPath": r"C:\Siao\component-store\staging\fixture-install-1",
            "canResume": True,
            "canCancel": True,
            "createdAtMs": 1,
            "updatedAtMs": 1,
        },
        SCHEMA_DIR / "operation-journal.schema.json",
    )
    lease_validator = Draft202012Validator(schemas["lease.schema.json"])
    validate_instance(
        lease_validator,
        {
            "schemaVersion": 1,
            "protocolVersion": 1,
            "leaseId": "fixture-lease-1",
            "consumerId": "fixture-consumer",
            "component": {
                "componentId": "fixture-model",
                "version": "1",
                "variant": {"platform": "windows"},
            },
            "artifactSha256": "00" * 32,
            "installation": "managed",
            "packageId": "11" * 32,
            "processId": 1,
            "ttlMs": 30000,
            "createdAtMs": 1,
            "lastHeartbeatAtMs": 1,
            "expiresAtMs": 30001,
        },
        SCHEMA_DIR / "lease.schema.json",
    )
    validate_instance(
        catalog_validator,
        v2_catalog_fixture(),
        SCHEMA_DIR / "catalog.schema.json",
    )
    invalid_archive_payload = v2_catalog_fixture()
    invalid_archive_payload["components"][0]["artifact"]["kind"] = "archive"
    assert_invalid(catalog_validator, invalid_archive_payload, "v2 archive artifact")
    invalid_distribution = v2_catalog_fixture()
    invalid_distribution["components"][0]["artifact"]["distribution"]["kind"] = "archive"
    assert_invalid(catalog_validator, invalid_distribution, "file artifact with archive distribution")
    print("schema-fixtures-valid")


if __name__ == "__main__":
    main()
