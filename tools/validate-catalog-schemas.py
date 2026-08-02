from __future__ import annotations

import json
from pathlib import Path

from jsonschema import Draft202012Validator


ROOT = Path(__file__).resolve().parents[1]
SCHEMA_DIR = ROOT / "schemas"
CATALOG_DIR = ROOT / "catalogs"


def read_json(path: Path) -> object:
    return json.loads(path.read_text(encoding="utf-8"))


def validate_instance(
    validator: Draft202012Validator, instance: object, path: Path
) -> None:
    errors = sorted(validator.iter_errors(instance), key=lambda error: list(error.path))
    if errors:
        messages = "\n".join(f"{path}: {error.message}" for error in errors)
        raise SystemExit(messages)


def main() -> None:
    schemas = {}
    for schema_path in sorted(SCHEMA_DIR.glob("*.schema.json")):
        schema = read_json(schema_path)
        Draft202012Validator.check_schema(schema)
        schemas[schema_path.name] = schema
        print(f"schema-valid: {schema_path}")

    catalog_validator = Draft202012Validator(schemas["catalog.schema.json"])
    for catalog_path in sorted(CATALOG_DIR.glob("*.json")):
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
    print("schema-fixtures-valid")


if __name__ == "__main__":
    main()
