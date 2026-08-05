from __future__ import annotations

import copy
import json
from pathlib import Path
from typing import Any

from jsonschema import Draft202012Validator


ROOT = Path(__file__).resolve().parents[1]
CATALOG_PATH = ROOT / "catalogs" / "common.verified.windows-x86_64.v2.json"
ADMISSION_PATH = ROOT / "catalogs" / "component-admission.v1.json"
SCHEMA_PATH = ROOT / "schemas" / "component-admission.schema.json"


def read_json(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def component_key(component: dict[str, Any]) -> str:
    variant = component["variant"]
    variant_key = ",".join(f"{key}={variant[key]}" for key in sorted(variant))
    return f'{component["componentId"]}@{component["version"]}[{variant_key}]'


def semantic_errors(
    catalog: dict[str, Any], admission: dict[str, Any]
) -> list[str]:
    errors: list[str] = []
    if admission["catalogId"] != catalog["catalogId"]:
        errors.append(
            "catalogId mismatch: "
            f'{admission["catalogId"]} != {catalog["catalogId"]}'
        )

    catalog_keys = {component_key(item) for item in catalog["components"]}
    admitted_keys: set[str] = set()
    product_local_keys: set[str] = set()
    seen_keys: set[str] = set()

    for review in admission["reviews"]:
        key = component_key(review["component"])
        if key in seen_keys:
            errors.append(f"duplicate admission review: {key}")
        seen_keys.add(key)

        classification = review["classification"]
        if classification == "product-local":
            product_local_keys.add(key)
            continue

        admitted_keys.add(key)
        if classification == "shared":
            consumers = review["consumerIds"]
            benefits = review["benefitReasons"]
            if len(consumers) < 2 and "support-asset" not in benefits:
                errors.append(
                    "shared review needs at least two consumers or support-asset: "
                    f"{key}"
                )

    for key in sorted(catalog_keys - admitted_keys):
        errors.append(f"catalog component missing admitted review: {key}")
    for key in sorted(admitted_keys - catalog_keys):
        errors.append(f"admitted review not present in catalog: {key}")
    for key in sorted(product_local_keys & catalog_keys):
        errors.append(f"product-local component present in common catalog: {key}")

    return errors


def assert_semantically_invalid(
    catalog: dict[str, Any], admission: dict[str, Any], description: str
) -> None:
    if not semantic_errors(catalog, admission):
        raise SystemExit(f"admission-negative-fixture-accepted: {description}")


def run_negative_fixtures(
    catalog: dict[str, Any], admission: dict[str, Any]
) -> None:
    missing = copy.deepcopy(admission)
    missing["reviews"].pop()
    assert_semantically_invalid(catalog, missing, "missing review")

    duplicate = copy.deepcopy(admission)
    duplicate["reviews"].append(copy.deepcopy(duplicate["reviews"][0]))
    assert_semantically_invalid(catalog, duplicate, "duplicate review")

    extra = copy.deepcopy(admission)
    extra_review = copy.deepcopy(extra["reviews"][0])
    extra_review["component"]["componentId"] = "unknown-component"
    extra["reviews"].append(extra_review)
    assert_semantically_invalid(catalog, extra, "extra admitted review")

    product_local = copy.deepcopy(admission)
    product_local["reviews"][0]["classification"] = "product-local"
    assert_semantically_invalid(catalog, product_local, "product-local in catalog")


def main() -> None:
    schema = read_json(SCHEMA_PATH)
    Draft202012Validator.check_schema(schema)
    validator = Draft202012Validator(schema)

    catalog = read_json(CATALOG_PATH)
    admission = read_json(ADMISSION_PATH)
    schema_errors = sorted(
        validator.iter_errors(admission), key=lambda error: list(error.path)
    )
    if schema_errors:
        messages = "\n".join(
            f"{ADMISSION_PATH}: {error.message}" for error in schema_errors
        )
        raise SystemExit(messages)

    errors = semantic_errors(catalog, admission)
    if errors:
        raise SystemExit("\n".join(errors))

    run_negative_fixtures(catalog, admission)
    print(
        "component-admission-valid: "
        f'{len(catalog["components"])} catalog components reviewed'
    )
    print("component-admission-negative-fixtures-valid")


if __name__ == "__main__":
    main()
