import json
import os
import urllib.request


route_url = os.environ["ROUTE_URL"]
with open("/opt/external-jwt/external-jwt", encoding="utf-8") as source:
    external_jwt = source.read().strip()

request = urllib.request.Request(
    route_url,
    headers={"Authorization": f"Bearer {external_jwt}"},
)
with urllib.request.urlopen(request, timeout=30) as response:
    assert response.status == 200, response.status
    body = json.load(response)

authorization = body["headers"].get("authorization")
assert authorization and authorization.startswith("Bearer "), authorization
print("PASS: Praxis attached the delegated bearer token")
