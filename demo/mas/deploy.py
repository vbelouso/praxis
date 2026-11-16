#!/usr/bin/env python3
"""Deploy or redeploy the permanent MAS demo blueprint with one command.

    python3 demo/mas/deploy.py

Requires Python 3, an existing workflow-delegation installation, and a
MAS-accepted SSO token (raw token or JSON containing access_token).
Save the token in demo/mas/.private/token, which is ignored by Git.
Use --token-file to read another file instead.
The current oc context supplies the MAS route. With permission to exec
into that release's MAS API pod, the command validates your token there
and ensures its verified identity is an administrator before uploading.
Existing administrators are preserved. Use --base-url for a remote MAS
API instead; this requires existing MAS admin access and never bootstraps
the current cluster. Repeated runs by the same MAS user
create or update the LLM, orchestrator, and two Agents in Inventory,
then link the blueprint to them. Existing resource and blueprint IDs
are preserved. The saved blueprint remains available after this command exits.

The checked-in LLM URL/model are defaults; override them for another LLM.
Agent service URLs follow --release and --namespace. This deploys a
blueprint; it does not submit a workflow or enable Workflow Delegation.
"""

import argparse
from copy import deepcopy
from datetime import datetime, timezone
import json
from pathlib import Path
import subprocess
import sys
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener


def ensure_admin(token, validator, collection):
    credentials = validator.validate(token)
    principal = credentials.username or credentials.user_id
    if not principal:
        raise RuntimeError("Validated token has no user identity")
    result = collection.update_one(
        {"_id": "app_settings"},
        {"$addToSet": {"admin_list": principal},
         "$set": {"updated_at": datetime.now(timezone.utc)}},
    )
    if result.matched_count != 1:
        raise RuntimeError("MAS settings have not been initialized")
    settings = collection.find_one({"_id": "app_settings"})
    if principal not in settings.get("admin_list", []):
        raise RuntimeError("Administrator update could not be verified")
    return principal


def bootstrap_in_pod():
    # These dependencies and configuration belong to the installed MAS image.
    import pymongo
    from config.app_config import AppConfig
    from global_utils.utils.util import get_mongo_url
    from outbound.auth.sso_validator import SSOTokenValidator

    config = AppConfig()
    if config.identity_provider_mode.strip().lower() != "prod":
        raise RuntimeError("Administrator bootstrap requires production SSO validation")
    validator = SSOTokenValidator(
        issuer_uri=config.sso_issuer_uri,
        audience=[item.strip() for item in config.sso_audience.split(",") if item.strip()],
        verify_ssl=config.sso_verify_ssl,
        timeout=config.sso_timeout,
        require_internal_user=config.require_internal_user,
    )
    with pymongo.MongoClient(get_mongo_url(), serverSelectionTimeoutMS=10000) as client:
        collection = client[config.mongo_db][config.settings_coll]
        principal = ensure_admin(sys.stdin.read().strip(), validator, collection)
    print(json.dumps({"admin_user": principal}))


def bootstrap_admin(release, namespace, token):
    try:
        result = subprocess.run(
            ["oc", "exec", "-i", "deployment/" + release + "-mas-api",
             "-n", namespace, "-c", "mas-api", "--", "python", "-c",
             Path(__file__).read_text(encoding="utf-8"), "--internal-bootstrap-admin"],
            input=token, check=True, capture_output=True, text=True, timeout=90,
        )
    except subprocess.SubprocessError:
        raise RuntimeError(
            "MAS admin bootstrap failed. Check your oc context, pod exec permission, "
            "and SSO token. No blueprint was uploaded."
        ) from None
    return json.loads(result.stdout)["admin_user"]


def load_blueprint(release, namespace, llm_url=None, llm_model=None):
    path = Path(__file__).with_name("orchestrator-a2a.blueprint.json")
    blueprint = json.loads(path.read_text(encoding="utf-8"))
    for node in blueprint["nodes"]:
        if node["rid"] in ("agent_a", "agent_b"):
            service = release + "-" + node["rid"].replace("_", "-")
            node["config"]["base_url"] = f"http://{service}.{namespace}.svc.cluster.local:8080/"
    if llm_url:
        blueprint["llms"][0]["config"]["base_url"] = llm_url
    if llm_model:
        blueprint["llms"][0]["config"]["model_name"] = llm_model
    return blueprint


def publish_inventory(api, blueprint):
    linked = deepcopy(blueprint)
    existing = []
    while True:
        page = api("GET", "/resources/resources.list?"
                   + urlencode({"limit": 1000, "offset": len(existing)}))
        existing.extend(page["resources"])
        if not page["pagination"]["has_more"]:
            break
        if not page["resources"]:
            raise RuntimeError("MAS returned an incomplete Inventory listing")

    pending = []
    for category in ("llms", "nodes"):
        for resource in linked[category]:
            if resource["type"] in ("user_question_node", "final_answer_node"):
                continue
            matches = [r for r in existing if r["category"] == category
                       and r["name"] == resource["name"]]
            if len(matches) > 1:
                raise RuntimeError(f"Multiple Inventory entries named {resource['name']!r}")
            if matches and matches[0]["type"] != resource["type"]:
                raise RuntimeError(f"Inventory entry {resource['name']!r} has a different type")
            pending.append((category, resource, matches))

    refs = {}
    for category, resource, matches in pending:
        config = resource["config"]
        if "llm" in config:
            config["llm"] = refs.get(config["llm"], config["llm"])
        payload = {"name": resource["name"], "config": config}
        if matches:
            resource_id = matches[0]["rid"]
            api("PUT", "/resources/resource.update", {**payload, "resourceId": resource_id})
            action = "updated"
        else:
            saved = api("POST", "/resources/resource.save",
                        {**payload, "category": category, "type": resource["type"]})
            resource_id = saved["rid"]
            action = "created"
        refs[resource["rid"]] = "$ref:" + resource_id
        print(f"inventory_{resource['rid']}={action} resource_id={resource_id}", flush=True)

    for category in ("llms", "nodes"):
        linked[category] = [{"rid": refs[r["rid"]]} if r["rid"] in refs else r
                            for r in linked[category]]
    for step in linked["plan"]:
        step["node"] = refs.get(step["node"], step["node"])
    return linked


def deploy(api, blueprint):
    matches = []
    skip = 0
    while True:
        page = api("GET", "/blueprints/available.blueprints.resolved.get?"
                   + urlencode({"skip": skip, "limit": 100}))
        matches.extend(doc for doc in page["items"]
                       if doc["spec_dict"]["name"] == blueprint["name"])
        skip += len(page["items"])
        if skip >= page["total"]:
            break
        if not page["items"]:
            raise RuntimeError("MAS returned an incomplete blueprint listing; refusing to create duplicates")
    if len(matches) > 1:
        raise RuntimeError("Multiple blueprints have the demo name; resolve duplicates before deploying")
    payload = {"blueprintRaw": json.dumps(blueprint)}
    if matches:
        blueprint_id = matches[0]["blueprint_id"]
        payload["blueprintId"] = blueprint_id
        api("PUT", "/blueprints/blueprint.update", payload)
        return blueprint_id, "updated"
    saved = api("POST", "/blueprints/blueprint.save", payload)
    return saved["blueprint_id"], "created"


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        # Never forward the admin bearer to a redirected host or login page.
        return None


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--token-file", type=Path, help="SSO token file; defaults to .private/token beside this script")
    parser.add_argument("--namespace", default="workflow-delegation")
    parser.add_argument("--release", default="workflow")
    parser.add_argument("--base-url", help="remote MAS API URL ending in /api; requires existing admin access")
    parser.add_argument("--llm-url", help="OpenAI-compatible API URL, including /v1")
    parser.add_argument("--llm-model", help="model ID served by the LLM")
    args = parser.parse_args()

    try:
        blueprint = load_blueprint(args.release, args.namespace, args.llm_url, args.llm_model)
        token_path = args.token_file or Path(__file__).resolve().parent / ".private" / "token"
        token_path = token_path.expanduser()
        try:
            token = token_path.read_text(encoding="utf-8").strip()
        except FileNotFoundError:
            raise RuntimeError(f"Save your SSO token in {token_path}") from None
        try:
            document = json.loads(token)
        except json.JSONDecodeError:
            document = None
        if isinstance(document, dict):
            token = document.get("access_token", "")
        if not isinstance(token, str):
            raise RuntimeError("Token file must contain a raw token or an access_token string")
        token = token.strip()
        if token.lower().startswith("bearer "):
            token = token[7:].strip()
        if not token:
            raise RuntimeError(f"Save your SSO token in {token_path}; the file is empty or has no access_token value")

        base_url = args.base_url
        if not base_url:
            result = subprocess.run(
                ["oc", "get", "route", args.release + "-mas", "-n", args.namespace,
                 "-o", "json", "--request-timeout=20s"],
                check=True, capture_output=True, text=True, timeout=30,
            )
            route = json.loads(result.stdout)["spec"]
            scheme = "https" if route.get("tls") else "http"
            base_url = scheme + "://" + route["host"] + route.get("path", "").rstrip("/") + "/api"
        base_url = base_url.rstrip("/")
        if urlsplit(base_url).scheme != "https":
            raise RuntimeError("Use an HTTPS MAS API URL to protect the admin bearer")
        if not args.base_url:
            principal = bootstrap_admin(args.release, args.namespace, token)
            print(f"admin_user={principal}", flush=True)
        opener = build_opener(NoRedirect())

        def api(method, path, payload=None):
            headers = {"Authorization": "Bearer " + token, "Accept": "application/json"}
            body = None
            if payload is not None:
                headers["Content-Type"] = "application/json"
                body = json.dumps(payload).encode("utf-8")
            request = Request(base_url + path, data=body, headers=headers, method=method)
            try:
                with opener.open(request, timeout=60) as response:
                    return json.load(response)
            except HTTPError as error:
                hint = " MAS requires a valid admin bearer for blueprint management." if error.code in (401, 403) else ""
                raise RuntimeError(f"{method} {path}: HTTP {error.code}.{hint}") from None

        blueprint = publish_inventory(api, blueprint)
        blueprint_id, action = deploy(api, blueprint)
        print(f"blueprint_id={blueprint_id}", flush=True)
        api("GET", "/blueprints/available.blueprints.resolved.get?"
            + urlencode({"blueprintId": blueprint_id}))
        print(f"blueprint_{action}=true")
        print("blueprint_resolved=true")
        print(f"mas_api={base_url}")
    except (OSError, ValueError, KeyError, RuntimeError, URLError,
            subprocess.SubprocessError) as error:
        # Do not include API response bodies, request headers, or token contents.
        raise SystemExit(f"Deployment failed: {error}") from None


if __name__ == "__main__":
    if sys.argv[1:] == ["--internal-bootstrap-admin"]:
        try:
            bootstrap_in_pod()
        except Exception:
            # Avoid disclosing credentials or database connection details.
            raise SystemExit("MAS admin bootstrap failed; check the SSO token and MAS settings") from None
    else:
        main()
