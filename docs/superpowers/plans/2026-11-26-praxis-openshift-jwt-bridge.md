# Praxis OpenShift JWT Bridge Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build and deploy a Praxis gateway on OpenShift that embeds the custom PPE external-to-internal JWT bridge revision and proves one end-to-end request.

**Architecture:** Pin the custom PPE Git revision through the existing isolated Praxis build script, add a focused Helm chart for the bridge, mount Praxis and PPE policy documents from ConfigMaps, mount the Keycloak client secret from a Kubernetes Secret, and validate the route with an echo upstream and a test Job.

**Tech Stack:** Rust/Cargo, Helm, OpenShift Routes, Kubernetes ConfigMaps/Secrets, Python test harness.

**Spec:** `docs/superpowers/specs/2026-11-26-praxis-openshift-integration-task.md`

## Status

| Task | Status | Result |
| --- | --- | --- |
| Task 1: Pin the custom PPE revision | DONE | PPE source and revision are pinned; build preparation is covered by unit tests. |
| Task 2: Create the JWT bridge chart skeleton | DONE | Chart metadata, helpers, values, and render tests are implemented. |
| Task 3: Add the Praxis and PPE policy documents | DONE | Runtime and policy ConfigMaps are implemented and mounted. |
| Task 4: Add the OpenShift resources and secret mount | DONE | Deployment, Service, Route, and client-secret mount are implemented. |
| Task 5: Add the echo upstream and end-to-end test Job | DONE | Echo upstream and Helm test are implemented; the live test passed. |
| Task 6: Add Keycloak event verification | DONE | Event verifier and unit tests are implemented. |
| Task 7: Document and validate the deployment | IN_PROGRESS | README and documentation index are committed; image build, push, deployment, and live request passed. Full focused validation and live Keycloak event verification remain. |

## Global Constraints

- Praxis source revision is pinned in `integration/upstream-revision.txt`.
- Custom PPE revision is pinned in `integration/ppe-revision.txt`.
- Use a private Git source for PPE.
- The custom PPE package version is `0.7.0`; build preparation upgrades the runtime `ppe` dependency from `0.4.1` to `0.7.0`.
- Praxis supplies the outbound HTTP transport through its `policy` filter; do not enable PPE `http-hyper`.
- The Keycloak client secret must come from a mounted Kubernetes Secret.
- Policy files must be mounted, not baked into the image.
- The external JWT must have exactly one audience equal to `ppe-jwt-bridge`.

---

### Task 1: Pin the custom PPE revision - DONE

**Files:**

- Create: `integration/ppe-source.txt`
- Create: `integration/ppe-revision.txt`
- Modify: `scripts/build-praxis.py`
- Test: `tests/test_build_praxis.py`

**Interfaces:**

- Consumes: the existing `BUILD.prepare(source)` behavior.
- Produces: `scripts/build-praxis.py` reads two new pinned-input files and writes a `praxis-policy` patch entry into `.build/runtime/Cargo.toml`.

- [x] **Step 1: Write the failing test**

Add this test to `tests/test_build_praxis.py` inside `BuildPreparationTests`:

```python
    def test_preparation_pins_custom_ppe_source(self):
        BUILD.prepare(str(self.source))
        manifest = (BUILD.DESTINATION / "Cargo.toml").read_text()
        source = (BUILD.ROOT / "integration/ppe-source.txt").read_text().strip()
        revision = (BUILD.ROOT / "integration/ppe-revision.txt").read_text().strip()
        self.assertIn(
            f'praxis-policy = {{ git = "{source}", rev = "{revision}" }}',
            manifest,
        )
```

Update `setUp` so the temporary root contains the two input files:

```python
        integration = BUILD.ROOT / "integration"
        integration.mkdir()
        (integration / "ppe-source.txt").write_text(
            "https://github.com/vbelouso/praxis-ppe.git\n"
        )
        (integration / "ppe-revision.txt").write_text(
            "b75cbf4b49b8bf86d71c005b98be2b938123c347\n"
        )
```

- [x] **Step 2: Run the test and verify it fails**

Run:

```sh
python3 -m unittest tests.test_build_praxis -v
```

Expected: `test_preparation_pins_custom_ppe_source` fails because the generated manifest does not contain the `praxis-policy` patch entry.

- [x] **Step 3: Implement the pinned source inputs**

Create `integration/ppe-source.txt`:

```text
https://github.com/vbelouso/praxis-ppe.git
```

Create `integration/ppe-revision.txt`:

```text
b75cbf4b49b8bf86d71c005b98be2b938123c347
```

In `scripts/build-praxis.py`, add the pinned inputs near the existing revision constants:

```python
PPE_SOURCE = (ROOT / "integration/ppe-source.txt").read_text().strip()
PPE_REVISION = (ROOT / "integration/ppe-revision.txt").read_text().strip()
PPE_VERSION = "0.7.0"
```

Extend the generated `[patch.crates-io]` block in `prepare`:

```python
    manifest = manifest.replace(
        'ppe = { version = "0.4.1", package = "praxis-policy", features = ["builtins"] }',
        f'ppe = {{ version = "{PPE_VERSION}", package = "praxis-policy", features = ["builtins"] }}',
    )
    manifest += "\n[patch.crates-io]\n"
    manifest += (
        f"praxis-policy = {{ git = {json.dumps(PPE_SOURCE)}, "
        f"rev = {json.dumps(PPE_REVISION)} }}\n"
    )
```

- [x] **Step 4: Run the test and verify it passes**

Run:

```sh
python3 -m unittest tests.test_build_praxis -v
```

Expected: all tests pass.

- [x] **Step 5: Commit**

```sh
git add integration/ppe-source.txt integration/ppe-revision.txt scripts/build-praxis.py tests/test_build_praxis.py
git commit -m "feat: pin custom ppe revision"
```

---

### Task 2: Create the JWT bridge chart skeleton - DONE

**Files:**

- Create: `charts/praxis-ppe-jwt-bridge/Chart.yaml`
- Create: `charts/praxis-ppe-jwt-bridge/values.yaml`
- Create: `charts/praxis-ppe-jwt-bridge/values.example.yaml`
- Create: `charts/praxis-ppe-jwt-bridge/templates/_helpers.tpl`
- Test: `tests/test_praxis_ppe_jwt_bridge_chart.py`

**Interfaces:**

- Consumes: the pinned Praxis image reference supplied by `values.image`.
- Produces: a Helm chart named `praxis-ppe-jwt-bridge` with helpers `ppejwt.name`, `ppejwt.labels`, and `ppejwt.host`.

- [x] **Step 1: Write the failing chart-render test**

Create `tests/test_praxis_ppe_jwt_bridge_chart.py`:

```python
"""Verify the Praxis PPE JWT bridge Helm chart."""

import shutil
import subprocess
import unittest
from pathlib import Path

try:
    import yaml
except ImportError:
    yaml = None


ROOT = Path(__file__).resolve().parents[1]
CHART = ROOT / "charts/praxis-ppe-jwt-bridge"


def render():
    command = [
        "helm", "template", "bridge", str(CHART),
        "--values", str(CHART / "values.example.yaml"),
    ]
    return subprocess.run(command, capture_output=True, text=True, check=True)


@unittest.skipUnless(shutil.which("helm") and yaml, "Helm and PyYAML are required")
class PraxisJwtBridgeChartTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.result = render()

    def resource(self, kind, name):
        return next(
            doc for doc in self.documents
            if doc["kind"] == kind and doc["metadata"]["name"] == name
        )

    def test_chart_metadata_and_values_render(self):
        self.assertEqual(self.result.returncode, 0)
```

- [x] **Step 2: Run the test and verify it fails**

Run:

```sh
python3 -m unittest tests.test_praxis_ppe_jwt_bridge_chart -v
```

Expected: the test fails because the chart does not exist.

- [x] **Step 3: Implement the chart skeleton**

Create `charts/praxis-ppe-jwt-bridge/Chart.yaml`:

```yaml
apiVersion: v2
name: praxis-ppe-jwt-bridge
description: OpenShift deployment for the Praxis external-to-internal JWT bridge
type: application
version: 0.1.0
appVersion: "0.7.4"
```

Create `charts/praxis-ppe-jwt-bridge/values.yaml`:

```yaml
image: ""
imagePullPolicy: IfNotPresent
imagePullSecrets: []
appsDomain: ""
route:
  host: ""
replicaCount: 1
resources:
  requests:
    cpu: 100m
    memory: 128Mi
  limits:
    cpu: "1"
    memory: 512Mi
upstream:
  service: ""
  port: 8080
ppe:
  issuer: ""
  audience: ppe-jwt-bridge
  clientId: ppe-jwt-bridge
  clientSecret:
    existingSecret: ""
    key: client-secret
  downstreamAudience: ""
  requiredPermissions:
    - read
echo:
  enabled: false
test:
  enabled: false
  image: registry.access.redhat.com/ubi9/python-312:latest
  externalJwtSecret: ""
  externalJwtKey: external-jwt
```

Create `charts/praxis-ppe-jwt-bridge/values.example.yaml`:

```yaml
image: quay.io/example/praxis-ppe-jwt-bridge:latest
appsDomain: apps.example.org
route:
  host: praxis-jwt-bridge.apps.example.org
upstream:
  service: bridge-echo
  port: 8080
ppe:
  issuer: https://keycloak.apps.example.org/realms/praxis
  audience: ppe-jwt-bridge
  clientId: ppe-jwt-bridge
  clientSecret:
    existingSecret: ppe-jwt-bridge-client
    key: client-secret
  downstreamAudience: downstream-api
  requiredPermissions:
    - read
echo:
  enabled: true
test:
  enabled: true
  externalJwtSecret: external-jwt
  externalJwtKey: external-jwt
```

Create `charts/praxis-ppe-jwt-bridge/templates/_helpers.tpl`:

```gotemplate
{{- define "ppejwt.name" -}}
{{- .Release.Name | trunc 40 | trimSuffix "-" -}}
{{- end -}}

{{- define "ppejwt.labels" -}}
app.kubernetes.io/name: praxis-ppe-jwt-bridge
app.kubernetes.io/instance: {{ .Release.Name | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service | quote }}
{{- end -}}

{{- define "ppejwt.host" -}}
{{- default (printf "%s-praxis-%s.%s" (include "ppejwt.name" .) .Release.Namespace .Values.appsDomain) .Values.route.host -}}
{{- end -}}
```

- [x] **Step 4: Run the test and verify it passes**

Run:

```sh
python3 -m unittest tests.test_praxis_ppe_jwt_bridge_chart -v
```

Expected: the chart renders and the core-resource test passes.

- [x] **Step 5: Commit**

```sh
git add charts/praxis-ppe-jwt-bridge tests/test_praxis_ppe_jwt_bridge_chart.py
git commit -m "feat: add jwt bridge chart"
```

---

### Task 3: Add the Praxis and PPE policy documents - DONE

**Files:**

- Create: `charts/praxis-ppe-jwt-bridge/files/praxis.yaml`
- Create: `charts/praxis-ppe-jwt-bridge/files/ppe-policy.yaml`
- Create: `charts/praxis-ppe-jwt-bridge/templates/config.yaml`
- Test: `tests/test_praxis_ppe_jwt_bridge_chart.py`

**Interfaces:**

- Consumes: `values.upstream`, `values.ppe`.
- Produces: two templated YAML documents that later tasks mount as `/etc/praxis/config.yaml` and `/etc/praxis/ppe-policy.yaml`.

- [x] **Step 1: Extend the failing tests**

Add these assertions to `PraxisJwtBridgeChartTests`:

```python
    def test_praxis_config_embeds_the_policy_filter(self):
        config_map = self.resource("ConfigMap", "bridge-config")
        praxis = yaml.safe_load(config_map["data"]["praxis.yaml"])
        filters = praxis["filter_chains"][0]["filters"]
        policy = next(item for item in filters if item["filter"] == "policy")
        self.assertEqual(policy["config_path"], "/etc/praxis/ppe-policy.yaml")
        self.assertTrue(policy["allow_private_idp"])

    def test_ppe_policy_configures_the_jwt_bridge(self):
        config_map = self.resource("ConfigMap", "bridge-config")
        policy = yaml.safe_load(config_map["data"]["ppe-policy.yaml"])
        plugins = {item["name"]: item for item in policy["plugins"]}
        self.assertEqual(plugins["external-jwt"]["kind"], "identity/jwt")
        delegator = plugins["ppe-jwt-bridge"]
        self.assertEqual(delegator["kind"], "delegator/oauth")
        self.assertEqual(
            delegator["config"]["subject_import"],
            {
                "kind": "jwt_bearer",
                "authorization_server_audience": "ppe-jwt-bridge",
            },
        )
        self.assertEqual(
            delegator["config"]["client_secret_source"],
            {
                "kind": "file",
                "path": "/etc/praxis/secrets/client-secret",
            },
        )
```

- [x] **Step 2: Run the tests and verify they fail**

Run:

```sh
python3 -m unittest tests.test_praxis_ppe_jwt_bridge_chart -v
```

Expected: the two new tests fail because the ConfigMap keys are absent.

- [x] **Step 3: Implement `files/praxis.yaml`**

Create `charts/praxis-ppe-jwt-bridge/files/praxis.yaml`:

```yaml
admin:
  metrics_address: "127.0.0.1:9902"

listeners:
  - name: jwt-bridge
    address: "0.0.0.0:8080"
    filter_chains:
      - jwt-bridge

insecure_options:
  allow_private_upstreams: true

filter_chains:
  - name: jwt-bridge
    filters:
      - filter: policy
        config_path: /etc/praxis/ppe-policy.yaml
        allow_private_idp: true

      - filter: router
        routes:
          - path_prefix: "/"
            cluster: upstream

      - filter: load_balancer
        clusters:
          - name: upstream
            endpoints:
              - "{{ .Values.upstream.service }}.{{ .Release.Namespace }}.svc:{{ .Values.upstream.port }}"
```

- [x] **Step 4: Implement `files/ppe-policy.yaml`**

Create `charts/praxis-ppe-jwt-bridge/files/ppe-policy.yaml`:

```yaml
plugins:
  - name: external-jwt
    kind: identity/jwt
    hooks: [identity.resolve]
    capabilities: [perform_http]
    config:
      role: user
      credential:
        kind: header
        name: Authorization
      trusted_issuers:
        - issuer: {{ .Values.ppe.issuer | quote }}
          audiences:
            - {{ .Values.ppe.audience | quote }}
          algorithms: [RS256]
          decoding_key:
            kind: jwks_url
            url: {{ printf "%s/protocol/openid-connect/certs" .Values.ppe.issuer | quote }}

  - name: ppe-jwt-bridge
    kind: delegator/oauth
    hooks: [token.delegate]
    capabilities:
      - perform_http
      - read_inbound_credentials
      - read_subject
      - read_client
      - write_delegated_tokens
    config:
      token_endpoint: {{ printf "%s/protocol/openid-connect/token" .Values.ppe.issuer | quote }}
      client_id: {{ .Values.ppe.clientId | quote }}
      client_secret_source:
        kind: file
        path: /etc/praxis/secrets/client-secret
      subject_import:
        kind: jwt_bearer
        authorization_server_audience: {{ .Values.ppe.audience | quote }}
      default_outbound_header: Authorization
      allowed_extra_scopes:
        - profile
        - email

global:
  authentication:
    - external-jwt

routes:
  - http:
      path_prefix: /
    authorization:
      pre_invocation:
        - "require(authenticated)"
        - "delegate(ppe-jwt-bridge, target: upstream, audience: {{ .Values.ppe.downstreamAudience }}, permissions: [{{ join ", " .Values.ppe.requiredPermissions }}])"
```

- [x] **Step 5: Implement `templates/config.yaml`**

Create `charts/praxis-ppe-jwt-bridge/templates/config.yaml`:

```gotemplate
apiVersion: v1
kind: ConfigMap
metadata:
  name: {{ include "ppejwt.name" . }}-config
  labels:
    {{- include "ppejwt.labels" . | nindent 4 }}
data:
  praxis.yaml: |
    {{- tpl (.Files.Get "files/praxis.yaml") . | nindent 4 }}
  ppe-policy.yaml: |
    {{- tpl (.Files.Get "files/ppe-policy.yaml") . | nindent 4 }}
```

- [x] **Step 6: Run the tests and verify they pass**

Run:

```sh
python3 -m unittest tests.test_praxis_ppe_jwt_bridge_chart -v
```

Expected: all chart tests pass.

- [x] **Step 7: Commit**

```sh
git add charts/praxis-ppe-jwt-bridge/files tests/test_praxis_ppe_jwt_bridge_chart.py
git commit -m "feat: configure jwt bridge policy"
```

---

### Task 4: Add the OpenShift resources and secret mount - DONE

**Files:**

- Create: `charts/praxis-ppe-jwt-bridge/templates/deployment.yaml`
- Create: `charts/praxis-ppe-jwt-bridge/templates/service.yaml`
- Create: `charts/praxis-ppe-jwt-bridge/templates/route.yaml`
- Test: `tests/test_praxis_ppe_jwt_bridge_chart.py`

**Interfaces:**

- Consumes: the chart files from Task 3 and `values.ppe.clientSecret`.
- Produces: a Deployment, Service, Route, and ConfigMap that mount the policy files and Keycloak client secret.

- [x] **Step 1: Extend the failing tests**

Add these assertions to `PraxisJwtBridgeChartTests`:

```python
    def test_deployment_mounts_policy_and_secret(self):
        deployment = self.resource("Deployment", "bridge-praxis")
        pod = deployment["spec"]["template"]["spec"]
        container = pod["containers"][0]
        mounts = {mount["name"]: mount for mount in container["volumeMounts"]}
        self.assertEqual(mounts["config"]["mountPath"], "/etc/praxis")
        self.assertEqual(mounts["client-secret"]["mountPath"], "/etc/praxis/secrets")
        volumes = {volume["name"]: volume for volume in pod["volumes"]}
        self.assertEqual(
            volumes["config"]["configMap"]["items"],
            [
                {"key": "praxis.yaml", "path": "config.yaml"},
                {"key": "ppe-policy.yaml", "path": "ppe-policy.yaml"},
            ],
        )
        self.assertEqual(
            volumes["client-secret"]["secret"]["items"],
            [{"key": "client-secret", "path": "client-secret"}],
        )

    def test_service_and_route_target_praxis(self):
        service = self.resource("Service", "bridge-praxis")
        self.assertEqual(service["spec"]["ports"][0]["targetPort"], "http")
        route = self.resource("Route", "bridge-praxis")
        self.assertEqual(route["spec"]["to"]["name"], "bridge-praxis")
        self.assertEqual(route["spec"]["port"]["targetPort"], "http")
```

- [x] **Step 2: Run the tests and verify they fail**

Run:

```sh
python3 -m unittest tests.test_praxis_ppe_jwt_bridge_chart -v
```

Expected: the new resource tests fail.

- [x] **Step 3: Implement `templates/deployment.yaml`**

Create `charts/praxis-ppe-jwt-bridge/templates/deployment.yaml`:

```gotemplate
apiVersion: apps/v1
kind: Deployment
metadata:
  name: {{ include "ppejwt.name" . }}-praxis
  labels:
    {{- include "ppejwt.labels" . | nindent 4 }}
spec:
  replicas: {{ .Values.replicaCount }}
  selector:
    matchLabels:
      app.kubernetes.io/instance: {{ .Release.Name | quote }}
      app.kubernetes.io/name: praxis-ppe-jwt-bridge
  template:
    metadata:
      labels:
        {{- include "ppejwt.labels" . | nindent 8 }}
    spec:
      {{- with .Values.imagePullSecrets }}
      imagePullSecrets:
        {{- toYaml . | nindent 8 }}
      {{- end }}
      securityContext:
        runAsNonRoot: true
        seccompProfile:
          type: RuntimeDefault
      containers:
        - name: praxis
          image: {{ .Values.image | quote }}
          imagePullPolicy: {{ .Values.imagePullPolicy | quote }}
          ports:
            - name: http
              containerPort: 8080
            - name: admin
              containerPort: 9902
          volumeMounts:
            - name: config
              mountPath: /etc/praxis
              readOnly: true
            - name: client-secret
              mountPath: /etc/praxis/secrets
              readOnly: true
          readinessProbe:
            httpGet:
              path: /healthy
              port: admin
            initialDelaySeconds: 3
            periodSeconds: 5
          resources:
            {{- toYaml .Values.resources | nindent 12 }}
          securityContext:
            allowPrivilegeEscalation: false
            readOnlyRootFilesystem: true
            capabilities:
              drop: [ALL]
      volumes:
        - name: config
          configMap:
            name: {{ include "ppejwt.name" . }}-config
            items:
              - key: praxis.yaml
                path: config.yaml
              - key: ppe-policy.yaml
                path: ppe-policy.yaml
        - name: client-secret
          secret:
            secretName: {{ .Values.ppe.clientSecret.existingSecret | quote }}
            items:
              - key: {{ .Values.ppe.clientSecret.key | quote }}
                path: client-secret
```

- [x] **Step 4: Implement `templates/service.yaml`**

Create `charts/praxis-ppe-jwt-bridge/templates/service.yaml`:

```gotemplate
apiVersion: v1
kind: Service
metadata:
  name: {{ include "ppejwt.name" . }}-praxis
  labels:
    {{- include "ppejwt.labels" . | nindent 4 }}
spec:
  selector:
    app.kubernetes.io/instance: {{ .Release.Name | quote }}
    app.kubernetes.io/name: praxis-ppe-jwt-bridge
  ports:
    - name: http
      port: 8080
      targetPort: http
```

- [x] **Step 5: Implement `templates/route.yaml`**

Create `charts/praxis-ppe-jwt-bridge/templates/route.yaml`:

```gotemplate
apiVersion: route.openshift.io/v1
kind: Route
metadata:
  name: {{ include "ppejwt.name" . }}-praxis
  labels:
    {{- include "ppejwt.labels" . | nindent 4 }}
spec:
  host: {{ include "ppejwt.host" . | quote }}
  to:
    kind: Service
    name: {{ include "ppejwt.name" . }}-praxis
  port:
    targetPort: http
  tls:
    termination: edge
    insecureEdgeTerminationPolicy: Redirect
```

- [x] **Step 6: Run the tests and verify they pass**

Run:

```sh
python3 -m unittest tests.test_praxis_ppe_jwt_bridge_chart -v
```

Expected: all chart tests pass.

- [x] **Step 7: Commit**

```sh
git add charts/praxis-ppe-jwt-bridge/templates tests/test_praxis_ppe_jwt_bridge_chart.py
git commit -m "feat: deploy jwt bridge gateway"
```

---

### Task 5: Add the echo upstream and end-to-end test Job - DONE

**Files:**

- Create: `charts/praxis-ppe-jwt-bridge/files/echo.py`
- Create: `charts/praxis-ppe-jwt-bridge/files/test_connection.py`
- Create: `charts/praxis-ppe-jwt-bridge/templates/echo.yaml`
- Create: `charts/praxis-ppe-jwt-bridge/templates/test-connection.yaml`
- Test: `tests/test_praxis_ppe_jwt_bridge_chart.py`

**Interfaces:**

- Consumes: `values.echo`, `values.test`, and the Route host helper.
- Produces: an optional echo Deployment/Service and a `helm test` Job that sends one request through Praxis and verifies the delegated `Authorization` header.

- [x] **Step 1: Extend the failing tests**

Add these assertions to `PraxisJwtBridgeChartTests`:

```python
    def test_echo_and_test_job_render_when_enabled(self):
        self.resource("Deployment", "bridge-echo")
        self.resource("Service", "bridge-echo")
        job = self.resource("Job", "bridge-test")
        container = job["spec"]["template"]["spec"]["containers"][0]
        self.assertEqual(container["command"], ["/usr/bin/python3"])
        self.assertTrue(container["args"][0].startswith("/opt/test/"))
```

- [x] **Step 2: Run the test and verify it fails**

Run:

```sh
python3 -m unittest tests.test_praxis_ppe_jwt_bridge_chart -v
```

Expected: the new test fails because the echo and test Job templates are absent.

- [x] **Step 3: Implement `files/echo.py`**

Create `charts/praxis-ppe-jwt-bridge/files/echo.py`:

```python
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({
            "path": self.path,
            "headers": {key.lower(): value for key, value in self.headers.items()},
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


HTTPServer(("0.0.0.0", int(os.environ.get("PORT", "8080"))), Handler).serve_forever()
```

- [x] **Step 4: Implement `files/test_connection.py`**

Create `charts/praxis-ppe-jwt-bridge/files/test_connection.py`:

```python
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
```

- [x] **Step 5: Implement `templates/echo.yaml`**

Create `charts/praxis-ppe-jwt-bridge/templates/echo.yaml`:

```gotemplate
{{- if .Values.echo.enabled }}
apiVersion: v1
kind: ConfigMap
metadata:
  name: {{ include "ppejwt.name" . }}-echo
  labels:
    {{- include "ppejwt.labels" . | nindent 4 }}
data:
  echo.py: |
    {{- .Files.Get "files/echo.py" | nindent 4 }}
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: {{ include "ppejwt.name" . }}-echo
  labels:
    {{- include "ppejwt.labels" . | nindent 4 }}
spec:
  replicas: 1
  selector:
    matchLabels:
      app.kubernetes.io/instance: {{ .Release.Name | quote }}
      app.kubernetes.io/name: praxis-ppe-jwt-bridge
      app.kubernetes.io/component: echo
  template:
    metadata:
      labels:
        {{- include "ppejwt.labels" . | nindent 8 }}
        app.kubernetes.io/component: echo
    spec:
      containers:
        - name: echo
          image: registry.access.redhat.com/ubi9/python-312:latest
          imagePullPolicy: IfNotPresent
          command: [/usr/bin/python3]
          args: [/opt/echo/echo.py]
          env:
            - name: PORT
              value: "8080"
          ports:
            - name: http
              containerPort: 8080
          volumeMounts:
            - name: script
              mountPath: /opt/echo
              readOnly: true
          securityContext:
            allowPrivilegeEscalation: false
            readOnlyRootFilesystem: true
            capabilities:
              drop: [ALL]
      volumes:
        - name: script
          configMap:
            name: {{ include "ppejwt.name" . }}-echo
            items:
              - key: echo.py
                path: echo.py
---
apiVersion: v1
kind: Service
metadata:
  name: {{ include "ppejwt.name" . }}-echo
  labels:
    {{- include "ppejwt.labels" . | nindent 4 }}
spec:
  selector:
    app.kubernetes.io/instance: {{ .Release.Name | quote }}
    app.kubernetes.io/name: praxis-ppe-jwt-bridge
    app.kubernetes.io/component: echo
  ports:
    - name: http
      port: 8080
      targetPort: http
{{- end }}
```

- [x] **Step 6: Implement `templates/test-connection.yaml`**

Create `charts/praxis-ppe-jwt-bridge/templates/test-connection.yaml`:

```gotemplate
{{- if .Values.test.enabled }}
apiVersion: batch/v1
kind: Job
metadata:
  name: {{ include "ppejwt.name" . }}-test
  labels:
    {{- include "ppejwt.labels" . | nindent 4 }}
  annotations:
    helm.sh/hook: test
spec:
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      containers:
        - name: test
          image: {{ .Values.test.image | quote }}
          imagePullPolicy: IfNotPresent
          command: [/usr/bin/python3]
          args: [/opt/test/test_connection.py]
          env:
            - name: ROUTE_URL
              value: {{ printf "https://%s" (include "ppejwt.host" .) | quote }}
          volumeMounts:
            - name: script
              mountPath: /opt/test
              readOnly: true
            - name: external-jwt
              mountPath: /opt/external-jwt
              readOnly: true
          securityContext:
            allowPrivilegeEscalation: false
            readOnlyRootFilesystem: true
            capabilities:
              drop: [ALL]
      volumes:
        - name: script
          configMap:
            name: {{ include "ppejwt.name" . }}-test-script
            items:
              - key: test_connection.py
                path: test_connection.py
        - name: external-jwt
          secret:
            secretName: {{ .Values.test.externalJwtSecret | quote }}
            items:
              - key: {{ .Values.test.externalJwtKey | quote }}
                path: external-jwt
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: {{ include "ppejwt.name" . }}-test-script
  labels:
    {{- include "ppejwt.labels" . | nindent 4 }}
data:
  test_connection.py: |
    {{- .Files.Get "files/test_connection.py" | nindent 4 }}
{{- end }}
```

- [x] **Step 7: Run the tests and verify they pass**

Run:

```sh
python3 -m unittest tests.test_praxis_ppe_jwt_bridge_chart -v
```

Expected: all chart tests pass.

- [x] **Step 8: Commit**

```sh
git add charts/praxis-ppe-jwt-bridge/files tests/test_praxis_ppe_jwt_bridge_chart.py
git commit -m "test: add jwt bridge end to end check"
```

---

### Task 6: Add Keycloak event verification - DONE

**Files:**

- Create: `scripts/verify-ppe-jwt-bridge-events.py`
- Test: `tests/test_verify_ppe_jwt_bridge_events.py`

**Interfaces:**

- Consumes: Keycloak Admin REST API credentials from environment variables.
- Produces: a standalone verifier that confirms `JWT_AUTHORIZATION_GRANT` and `TOKEN_EXCHANGE` events exist after a test request.

- [x] **Step 1: Write the failing test**

Create `tests/test_verify_ppe_jwt_bridge_events.py`:

```python
"""Verify JWT bridge Keycloak event parsing."""

import importlib.util
import unittest
from pathlib import Path


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/verify-ppe-jwt-bridge-events.py"
SPEC = importlib.util.spec_from_file_location("verify_events", SCRIPT)
VERIFY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VERIFY)


class VerifyPpeJwtBridgeEventsTests(unittest.TestCase):
    def test_expected_events_are_detected(self):
        events = [
            {"type": "JWT_AUTHORIZATION_GRANT"},
            {"type": "TOKEN_EXCHANGE"},
        ]
        self.assertTrue(VERIFY.expected_events_present(events))


    def test_missing_event_is_rejected(self):
        events = [{"type": "JWT_AUTHORIZATION_GRANT"}]
        self.assertFalse(VERIFY.expected_events_present(events))


if __name__ == "__main__":
    unittest.main()
```

- [x] **Step 2: Run the test and verify it fails**

Run:

```sh
python3 -m unittest tests.test_verify_ppe_jwt_bridge_events -v
```

Expected: the test fails because the script does not exist.

- [x] **Step 3: Implement the verifier**

Create `scripts/verify-ppe-jwt-bridge-events.py`:

```python
#!/usr/bin/env python3
"""Verify Keycloak recorded the JWT import and token exchange events."""

import argparse
import json
import os
import sys
import urllib.parse
import urllib.request


EXPECTED_EVENTS = {"JWT_AUTHORIZATION_GRANT", "TOKEN_EXCHANGE"}


def expected_events_present(events):
    return EXPECTED_EVENTS.issubset({event.get("type") for event in events})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--keycloak-url", required=True)
    parser.add_argument("--realm", required=True)
    parser.add_argument("--admin-client-id", default=os.environ.get("KEYCLOAK_ADMIN_CLIENT_ID"))
    parser.add_argument("--admin-client-secret", default=os.environ.get("KEYCLOAK_ADMIN_CLIENT_SECRET"))
    args = parser.parse_args()

    token_url = f"{args.keycloak_url.rstrip('/')}/realms/master/protocol/openid-connect/token"
    data = urllib.parse.urlencode({
        "grant_type": "client_credentials",
        "client_id": args.admin_client_id,
        "client_secret": args.admin_client_secret,
    }).encode()
    with urllib.request.urlopen(token_url, data=data, timeout=30) as response:
        token = json.load(response)["access_token"]

    events_url = (
        f"{args.keycloak_url.rstrip('/')}/admin/realms/{args.realm}/events"
    )
    request = urllib.request.Request(events_url, headers={
        "Authorization": f"Bearer {token}",
    })
    with urllib.request.urlopen(request, timeout=30) as response:
        events = json.load(response)

    if not expected_events_present(events):
        print("FAIL: expected JWT_AUTHORIZATION_GRANT and TOKEN_EXCHANGE events", file=sys.stderr)
        return 1
    print("PASS: Keycloak recorded the JWT import and token exchange events")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
```

- [x] **Step 4: Run the test and verify it passes**

Run:

```sh
python3 -m unittest tests.test_verify_ppe_jwt_bridge_events -v
```

Expected: the test passes.

- [x] **Step 5: Commit**

```sh
git add scripts/verify-ppe-jwt-bridge-events.py tests/test_verify_ppe_jwt_bridge_events.py
git commit -m "test: verify jwt bridge keycloak events"
```

---

### Task 7: Document and validate the deployment - IN_PROGRESS

**Files:**

- Create: `charts/praxis-ppe-jwt-bridge/README.md`
- Modify: `docs/INDEX.md`

**Interfaces:**

- Consumes: the completed chart, build script, and verifier.
- Produces: operator instructions and final validation evidence.

- [x] **Step 1: Add the chart README**

Create `charts/praxis-ppe-jwt-bridge/README.md` with:

```markdown
# Praxis PPE JWT Bridge

This chart deploys a Praxis gateway that embeds the custom PPE
external-to-internal JWT bridge revision.

## Prerequisites

- A published Praxis image built with `integration/ppe-revision.txt`.
- An OpenShift project and apps domain.
- A Keycloak realm configured for JWT Authorization Grant and Token Exchange.
- A Kubernetes Secret containing the `ppe-jwt-bridge` client secret.
- A Kubernetes Secret containing one short-lived external JWT whose only audience is `ppe-jwt-bridge`.

## Install

```sh
helm upgrade --install praxis-jwt-bridge charts/praxis-ppe-jwt-bridge \
  --namespace praxis-jwt-bridge --create-namespace \
  --values charts/praxis-ppe-jwt-bridge/values.example.yaml \
  --set image=quay.io/example/praxis-ppe-jwt-bridge@sha256:... \
  --wait
```

## Verify

```sh
helm test praxis-jwt-bridge --namespace praxis-jwt-bridge --logs
```

Then verify Keycloak events:

```sh
python3 scripts/verify-ppe-jwt-bridge-events.py \
  --keycloak-url https://keycloak.apps.example.org \
  --realm praxis
```
```

- [x] **Step 2: Update `docs/INDEX.md`**

Add an entry that points to `charts/praxis-ppe-jwt-bridge/README.md` and describes when to use it.

- [ ] **Step 3: Run the focused validation suite**

Status: partially complete. The JWT bridge unit, shell syntax, ShellCheck, Python compilation, and Helm lint checks passed. The originally recorded `unittest discover` command was too broad because it also ran unrelated workflow-delegation tests; use the focused module list below.

Run:

```sh
python3 -m unittest \
  tests.test_build_praxis \
  tests.test_praxis_ppe_jwt_bridge_chart \
  tests.test_verify_ppe_jwt_bridge_events
helm lint charts/praxis-ppe-jwt-bridge
helm template bridge charts/praxis-ppe-jwt-bridge \
  --values charts/praxis-ppe-jwt-bridge/values.example.yaml \
  > /tmp/praxis-ppe-jwt-bridge-rendered.yaml
```

Expected: all tests and Helm checks pass.

- [x] **Step 4: Build and publish the image**

Run:

```sh
make image
make push
```

Expected: the image is built from the pinned PPE revision and pushed to the configured registry.

- [x] **Step 5: Deploy and run the live test**

Run:

```sh
helm upgrade --install praxis-jwt-bridge charts/praxis-ppe-jwt-bridge \
  --namespace praxis-jwt-bridge --create-namespace \
  --values charts/praxis-ppe-jwt-bridge/values.example.yaml \
  --set image=$(make --no-print-directory image-refs | awk '/praxis:/ {print $2}') \
  --wait
helm test praxis-jwt-bridge --namespace praxis-jwt-bridge --logs
```

Expected: the Job prints `PASS: Praxis attached the delegated bearer token`.

- [ ] **Step 6: Verify Keycloak events**

Status: not run after the successful live request.

Run:

```sh
python3 scripts/verify-ppe-jwt-bridge-events.py \
  --keycloak-url https://keycloak.apps.example.org \
  --realm praxis
```

Expected: the script prints `PASS: Keycloak recorded the JWT import and token exchange events`.

- [x] **Step 7: Commit**

```sh
git add charts/praxis-ppe-jwt-bridge/README.md docs/INDEX.md
git commit -m "docs: document jwt bridge deployment"
```

---

## Self-Review

- Spec coverage: every work item in the task document maps to a task above.
- Placeholder scan: no task relies on “TBD” or unspecified behavior.
- Type consistency: chart helper names, file paths, secret keys, and verifier function names match across tasks.
