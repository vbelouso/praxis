#!/usr/bin/env python3
"""Create or update the MAS Inventory entries defined in a JSON file."""

import argparse
import json
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

DEFAULT_BASE_URL = (
    "https://workflow-mas-workflow-delegation.apps.cn-ai-lab.2vn8.p1.openshiftapps.com/api"
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--token-file", required=True)
    parser.add_argument("--inventory-file", required=True, type=Path)
    parser.add_argument("--base-url", default=DEFAULT_BASE_URL)
    args = parser.parse_args()

    try:
        token_text = Path(args.token_file).expanduser().read_text(encoding="utf-8").strip()
        inventory = json.loads(args.inventory_file.expanduser().read_text(encoding="utf-8"))
    except OSError:
        raise SystemExit("Cannot read token or inventory file") from None
    except json.JSONDecodeError as error:
        raise SystemExit(f"Invalid JSON: {error}") from None

    try:
        token_doc = json.loads(token_text)
    except json.JSONDecodeError:
        token_doc = None
    token = token_doc.get("access_token", "") if isinstance(token_doc, dict) else token_text
    if not isinstance(token, str) or not token.strip():
        raise SystemExit("Token file is empty or has no access_token value")
    token = token.strip()
    if token.lower().startswith("bearer "):
        token = token[7:].strip()
    base_url = args.base_url.rstrip("/")

    def call(method, path, payload=None):
        headers = {"Accept": "application/json", "Authorization": "Bearer " + token}
        body = None
        if payload is not None:
            headers["Content-Type"] = "application/json"
            body = json.dumps(payload).encode("utf-8")
        request = Request(base_url + path, data=body, headers=headers, method=method)
        try:
            with urlopen(request, timeout=30) as response:
                return json.loads(response.read())
        except HTTPError as error:
            raise RuntimeError(f"{method} {path}: HTTP {error.code}") from None

    resources = inventory.get("resources")
    if not isinstance(resources, list) or not resources:
        raise SystemExit("Inventory file must contain a non-empty resources array")

    ids = {}
    for item in resources:
        for field in ("key", "category", "type", "name", "config"):
            if field not in item:
                raise SystemExit(f"Inventory resource is missing {field}")
        key = item["key"]
        if key in ids:
            raise SystemExit(f"Duplicate inventory resource key: {key}")

        def resolve(value):
            if isinstance(value, dict):
                return {name: resolve(child) for name, child in value.items()}
            if isinstance(value, list):
                return [resolve(child) for child in value]
            if isinstance(value, str) and value.startswith("$resource:"):
                ref_key = value[len("$resource:"):]
                if ref_key not in ids:
                    raise SystemExit(f"Resource {key} references a later or unknown key: {ref_key}")
                return "$ref:" + ids[ref_key]
            return value

        category = item["category"]
        listed = call(
            "GET",
            "/resources/resources.list?" + urlencode({"category": category, "limit": 1000}),
        )
        matches = [
            resource for resource in listed.get("resources", [])
            if resource.get("name") == item["name"]
        ]
        if len(matches) > 1:
            raise SystemExit(f"Multiple Inventory entries named {item['name']!r}; resolve duplicates first")
        if matches and matches[0].get("type") != item["type"]:
            raise SystemExit(f"An Inventory entry named {item['name']!r} has a different type")

        config = resolve(item["config"])
        if matches:
            resource_id = matches[0]["rid"]
            call(
                "PUT",
                "/resources/resource.update",
                {"resourceId": resource_id, "name": item["name"], "config": config},
            )
            action = "updated"
        else:
            saved = call(
                "POST",
                "/resources/resource.save",
                {
                    "category": category,
                    "type": item["type"],
                    "name": item["name"],
                    "config": config,
                },
            )
            resource_id = saved["rid"]
            action = "created"
        ids[key] = resource_id
        print(f"{key}={action} resource_id={resource_id}")


if __name__ == "__main__":
    main()
